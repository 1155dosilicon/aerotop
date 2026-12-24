//! Estado do programa, coleta a cada segundo, teclas e ações.
use crate::collect::disk::Disk;
use crate::collect::gpu::Gpu;
use crate::collect::net::Net;
use crate::collect::procs;
use crate::collect::procs::{Details, Proc, Procs};
use crate::collect::sys::{self, Counts, Cpu, CpuFreq, CpuInfo, CpuTemp, Load, Mem, Psi, RamSticks, Zram};
use crate::ui::draw::R;
use crate::util::{errno, pidfd_kill, pidfd_open};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Segundos de histórico guardados (uma coluna de gráfico cada).
pub const HIST: usize = 600;

/// Degraus de prioridade (valor "nice": menor = mais prioridade).
/// Para em -15 de propósito: -20 pode travar o resto do sistema.
pub const NIVEIS: [(i32, &str); 6] =
    [(19, "Baixa"), (10, "Abaixo do normal"), (0, "Normal"), (-5, "Acima do normal"), (-10, "Alta"), (-15, "Muito alta")];

pub fn nivel_nome(nice: i32) -> &'static str {
    NIVEIS.iter().find(|(n, _)| nice >= *n).map_or("Muito alta", |(_, s)| *s)
}

/// Próximo degrau de [`NIVEIS`] a partir do valor nice `atual`, andando
/// `passo` (+1 = mais prioridade). `None` se já está na ponta.
///
/// Parte do valor, e não do degrau mais próximo, porque um processo pode estar
/// entre dois degraus (o zsh usa nice 5 nos comandos em segundo plano). Degrau
/// com o mesmo nome do atual é pulado: na tela, nada teria mudado.
pub fn proximo_nivel(atual: i32, passo: isize) -> Option<(i32, &'static str)> {
    let mut cand: Vec<_> = NIVEIS.into_iter().filter(|(n, _)| if passo > 0 { *n < atual } else { *n > atual }).collect();
    cand.sort_by_key(|(n, _)| (n - atual).abs());
    cand.iter().find(|(_, nome)| *nome != nivel_nome(atual)).or(cand.last()).copied()
}

/// Nice da thread `tid` (o PID é a thread principal). `Err` traz o errno.
fn nice_de(tid: i32) -> Result<i32, i32> {
    // SAFETY: chamadas simples da libc; errno é zerado antes porque -1 é um valor válido.
    unsafe {
        *libc::__errno_location() = 0;
        let v = libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t);
        let e = errno();
        if v == -1 && e != 0 { Err(e) } else { Ok(v) }
    }
}

/// Threads do processo, com a principal sempre em primeiro.
fn tids(pid: i32) -> Vec<i32> {
    let mut v = vec![pid];
    if let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        v.extend(rd.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|t: &i32| *t != pid));
    }
    v
}

/// Uma thread com nice `n` ainda precisa mudar, para o processo ir de `atual`
/// para `novo`? Ao baixar a prioridade, as que já estão mais baixas ficam: o
/// Chrome e a Steam têm threads em 19 de propósito, e subi-las pediria a senha.
fn falta_mudar(n: i32, atual: i32, novo: i32) -> bool {
    if novo > atual { n < novo } else { n != novo }
}

/// Muda o nice de todas as threads: no Linux ele é de cada thread, e mudar só
/// o PID mexeria apenas na principal. `atual` é o da principal. `Err` traz o errno.
fn mudar_nice(pid: i32, atual: i32, novo: i32) -> Result<(), i32> {
    let mut feitas = HashSet::new();
    // repete até não aparecer thread nova: uma criada no meio herda o nice de
    // quem a criou. O limite só evita ficar preso num programa que cria sem parar.
    for _ in 0..20 {
        let mut novas = false;
        for t in tids(pid) {
            if !feitas.insert(t) {
                continue;
            }
            novas = true;
            if t != pid && nice_de(t).is_ok_and(|n| !falta_mudar(n, atual, novo)) {
                continue;
            }
            // SAFETY: setpriority só recebe inteiros.
            if unsafe { libc::setpriority(libc::PRIO_PROCESS, t as libc::id_t, novo) } != 0 {
                match errno() {
                    // thread que acabou no meio do caminho
                    libc::ESRCH if t != pid => {}
                    e => return Err(e),
                }
            }
        }
        if !novas {
            break;
        }
    }
    Ok(())
}

/// Coluna que ordena a lista de processos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Col {
    Cpu,
    Mem,
    Disco,
    Gpu,
    Nome,
    Pid,
}

impl Col {
    /// Na ordem em que a tecla 'o' passa por elas.
    pub const TODAS: [Col; 6] = [Col::Cpu, Col::Mem, Col::Disco, Col::Gpu, Col::Nome, Col::Pid];

    /// Direção ao escolher a coluna: maior uso primeiro, mas nome e PID do menor para o maior.
    fn desc_padrao(self) -> bool {
        !matches!(self, Col::Nome | Col::Pid)
    }

    /// Valor numérico da coluna; `None` = sem dado (vai para o fim da lista).
    fn valor(self, p: &Proc) -> Option<f64> {
        match self {
            Col::Cpu => Some(p.cpu),
            Col::Mem => Some(p.rss as f64),
            Col::Pid => Some(p.pid as f64),
            Col::Disco => p.disk(),
            Col::Gpu => p.gpu,
            Col::Nome => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ordem {
    pub col: Col,
    pub desc: bool,
}

impl Ordem {
    fn de(col: Col) -> Ordem {
        Ordem { col, desc: col.desc_padrao() }
    }

    /// Seta para o cabeçalho da coluna.
    pub fn seta(self) -> &'static str {
        if self.desc { "▼" } else { "▲" }
    }

    fn cmp(self, a: &Proc, b: &Proc) -> Ordering {
        let dir = |o: Ordering| if self.desc { o.reverse() } else { o };
        let o = if self.col == Col::Nome {
            dir(a.name.chars().flat_map(char::to_lowercase).cmp(b.name.chars().flat_map(char::to_lowercase)))
        } else {
            match (self.col.valor(a), self.col.valor(b)) {
                (Some(x), Some(y)) => dir(x.total_cmp(&y)),
                // sem dado fica no fim nas duas direções
                (x, y) => y.is_some().cmp(&x.is_some()),
            }
        };
        // empate: sempre o mesmo critério, para as linhas não dançarem
        o.then(b.cpu.total_cmp(&a.cpu)).then(b.rss.cmp(&a.rss)).then(a.pid.cmp(&b.pid))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Cpu,
    Gpu,
    Proc,
    Disco,
}

/// Um valor por segundo desde que o programa abriu, seja qual for a aba na
/// tela. Segundo sem leitura entra como NaN: o gráfico o deixa vazio e os
/// outros continuam no lugar certo do tempo.
#[derive(Default)]
pub struct Hist {
    // em %
    pub cpu: VecDeque<f64>,
    pub mem: VecDeque<f64>,
    pub zram: VecDeque<f64>,
    pub gpu: VecDeque<f64>,
    pub vram: VecDeque<f64>,
    pub disco: VecDeque<f64>,
    // em bytes/s
    pub rx: VecDeque<f64>,
    pub tx: VecDeque<f64>,
}

#[derive(Clone, Copy)]
pub enum Sev {
    Info,
    Warn,
    Error,
}

pub struct Toast {
    pub text: String,
    pub sev: Sev,
    pub until: Instant,
}

pub struct Dialog {
    pub pid: i32,
    pub name: String,
    pub yes: bool,
    /// já recebeu o SIGTERM e não saiu: "sim" agora manda SIGKILL
    pub forcar: bool,
    /// "alça" do processo aberta quando o diálogo apareceu: o sinal vai para
    /// ele mesmo que o PID seja reaproveitado por outro. `None` em kernel
    /// antigo (< 5.3), onde só dá para conferir o início do processo de novo.
    pidfd: Option<OwnedFd>,
    start: u64,
}

impl Dialog {
    /// Pergunta sem processo por trás, para os testes da tela.
    #[cfg(test)]
    pub fn falso(pid: i32, name: &str, forcar: bool) -> Dialog {
        Dialog { pid, name: name.into(), yes: true, forcar, pidfd: None, start: 0 }
    }
}

/// Quanto esperar o processo sair antes de oferecer "Forçar".
const ESPERA: Duration = Duration::from_secs(3);
/// Intervalo das conferências nesse tempo (o laço dorme entre elas).
const VIGIA: Duration = Duration::from_millis(150);

/// Processo que recebeu o pedido para encerrar e ainda pode estar saindo.
struct Saindo {
    pid: i32,
    name: String,
    pidfd: Option<OwnedFd>,
    start: u64,
    prazo: Instant,
    /// o sinal foi o SIGKILL
    forcado: bool,
    /// aviso de "pedido enviado", que sai da tela quando o processo fecha
    aviso: String,
}

/// O processo já saiu? Não bloqueia: o pidfd fica legível quando ele termina.
fn saiu(pidfd: Option<&OwnedFd>, pid: i32, start: u64) -> bool {
    match pidfd {
        Some(fd) => {
            let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: um único pollfd válido; espera zero.
            unsafe { libc::poll(&mut p, 1, 0) > 0 && p.revents & libc::POLLIN != 0 }
        }
        None => !procs::is_same(pid, start),
    }
}

/// Detalhes do processo sob o cursor, relidos a cada segundo.
struct DetCache {
    id: (i32, u64),
    tique: u64,
    det: Option<Details>,
}

pub struct App {
    pub tab: Tab,
    pub cpu: Cpu,
    pub cpu_temp: CpuTemp,
    pub cpu_name: String,
    pub load: Load,
    pub mem: Mem,
    pub ram: RamSticks,
    pub cpu_info: CpuInfo,
    pub freq: CpuFreq,
    pub psi: Psi,
    pub counts: Counts,
    pub zram: Zram,
    pub gpu: Gpu,
    pub gpu_use: Option<f64>,
    pub hist: Hist,
    pub net: Net,
    pub disk: Disk,
    pub procs: Procs,
    procs_age: u32,
    /// índices de `procs.list` depois do filtro
    pub view: Vec<usize>,
    pub ordem: Ordem,
    pub cursor: usize,
    pub scroll: usize,
    /// o usuário já escolheu uma linha; antes disso o cursor fica na primeira
    /// em vez de descer junto com o processo que estava lá
    escolheu: bool,
    /// o processo escolhido saiu da lista (fechou, ou a busca o escondeu) e o
    /// cursor caiu em outro, que o usuário não escolheu
    perdeu: bool,
    /// a rolagem acompanha o cursor; a rodinha solta quando ele sai da tela
    segue: bool,
    pub filter: String,
    pub filter_open: bool,
    pub filter_focus: bool,
    pub show_kthreads: bool,
    /// linha de comando dos processos que já apareceram na tela
    cmds: HashMap<i32, Option<String>>,
    det: Option<DetCache>,
    /// detalhes embaixo da tabela (tela alta)
    pub det_painel: bool,
    /// detalhes numa janela por cima da tabela (tela baixa)
    pub det_janela: bool,
    /// a tela não tem altura para os detalhes embaixo da tabela; quem sabe é o desenho
    pub compacto: bool,
    pub ajuda: bool,
    pub dialog: Option<Dialog>,
    pub toasts: Vec<Toast>,
    tx: Sender<(String, Sev)>,
    rx: Receiver<(String, Sev)>,
    pub pending: usize,
    /// trocado nos testes, para não abrir janela de senha
    pkexec: &'static str,
    saindo: Vec<Saindo>,
    /// segundos coletados desde o início; faz a grade dos gráficos andar com os dados
    pub tiques: u64,
    pub me: u32,
    // áreas clicáveis, preenchidas pelo desenho
    pub tab_hits: Vec<(R, Tab)>,
    /// cabeçalhos clicáveis da tabela, para ordenar
    pub header_hits: Vec<(R, Col)>,
    /// linhas da tabela; só muda por [`App::set_table_rows`]
    table_rows: R,
    pub dialog_hits: [R; 2],
}

impl App {
    pub fn new() -> Self {
        let mut cpu = Cpu::default();
        cpu.sample();
        let mut mem = Mem::default();
        mem.sample();
        let mut gpu = Gpu::new();
        gpu.sample();
        gpu.read_sensors(true, true);
        let (tx, rx) = channel();
        let ram = sys::ram_sticks(mem.total);
        let mut app = App {
            tab: Tab::Cpu,
            cpu,
            cpu_temp: CpuTemp::new(),
            cpu_name: sys::cpu_name(),
            load: Load::default(),
            mem,
            ram,
            cpu_info: CpuInfo::read(),
            freq: CpuFreq::new(),
            psi: Psi::default(),
            counts: Counts::default(),
            zram: Zram::new(),
            gpu,
            gpu_use: None,
            hist: Hist::default(),
            net: Net::new(),
            disk: Disk::new(),
            procs: Procs::new(),
            procs_age: 0,
            view: Vec::new(),
            ordem: Ordem::de(Col::Cpu),
            cursor: 0,
            scroll: 0,
            escolheu: false,
            perdeu: false,
            segue: true,
            filter: String::new(),
            filter_open: false,
            filter_focus: false,
            show_kthreads: false,
            cmds: HashMap::new(),
            det: None,
            det_painel: true,
            det_janela: false,
            compacto: false,
            ajuda: false,
            dialog: None,
            toasts: Vec::new(),
            tx,
            rx,
            pending: 0,
            pkexec: "pkexec",
            saindo: Vec::new(),
            tiques: 0,
            // SAFETY: getuid nunca falha.
            me: unsafe { libc::getuid() },
            tab_hits: Vec::new(),
            header_hits: Vec::new(),
            table_rows: R::default(),
            dialog_hits: [R::default(); 2],
        };
        app.load.sample();
        app.sample_tab();
        app
    }

    // ───────────── coleta a cada 1 s ─────────────
    pub fn tick(&mut self) {
        self.tiques += 1;
        // o que tem histórico (ou aparece na barra de abas) é lido sempre
        self.cpu.sample();
        self.load.sample();
        self.mem.sample();
        self.zram.sample();
        self.disk.sample();
        self.net.sample();
        if self.gpu.ok() {
            self.gpu_use = self.gpu.sample();
            if self.tab != Tab::Gpu {
                self.gpu.read_sensors(false, false);
            }
        }
        self.sample_tab();
        self.guarda_hist();
        if self.tab == Tab::Proc {
            self.procs.set_gpu(&self.gpu.by_pid);
            self.procs_age += 1;
            if self.procs_age >= 3 {
                self.refresh_procs();
            }
        }
    }

    /// O que só uma aba mostra: lido a cada segundo com ela aberta e uma vez ao
    /// entrar, para não aparecer com valor velho.
    fn sample_tab(&mut self) {
        match self.tab {
            Tab::Cpu => {
                if self.cpu_temp.ok() {
                    self.cpu_temp.sample();
                }
                self.freq.sample();
                self.psi.sample();
                self.counts.sample();
            }
            Tab::Gpu => self.gpu.read_sensors(true, true),
            Tab::Disco => {
                self.disk.sample_details();
                self.net.sample_details();
                self.psi.sample();
            }
            Tab::Proc => {}
        }
    }

    fn guarda_hist(&mut self) {
        let h = &mut self.hist;
        push(&mut h.cpu, Some(self.cpu.total));
        push(&mut h.mem, Some(self.mem.percent));
        push(&mut h.zram, self.zram.stats.as_ref().map(|z| z.pct()));
        push(&mut h.gpu, self.gpu_use);
        push(&mut h.vram, self.gpu.sens.vram_pct());
        push(&mut h.disco, self.disk.active());
        let nic = self.net.main();
        push(&mut h.rx, nic.and_then(|n| n.rx));
        push(&mut h.tx, nic.and_then(|n| n.tx));
    }

    // ───────────── processos ─────────────
    pub fn refresh_procs(&mut self) {
        let keep = self.cursor_id();
        // sem CPU% novo (leitura colada na anterior): tenta de novo no próximo segundo
        self.procs_age = if self.procs.update(self.mem.total) { 0 } else { 2 };
        self.procs.set_gpu(&self.gpu.by_pid);
        self.cmds.clear();
        self.rebuild_view(keep);
    }

    /// (PID, nascimento) do processo sob o cursor.
    fn cursor_id(&self) -> Option<(i32, u64)> {
        self.selecionado().map(|p| (p.pid, p.start))
    }

    pub fn selecionado(&self) -> Option<&Proc> {
        Some(&self.procs.list[*self.view.get(self.cursor)?])
    }

    /// Linha de comando para a tabela: só é lida para quem aparece na tela.
    pub fn comando(&mut self, pid: i32) -> Option<&str> {
        self.cmds.entry(pid).or_insert_with(|| procs::cmdline(pid)).as_deref()
    }

    /// Detalhes do processo sob o cursor. `None` se ele já saiu.
    pub fn detalhes(&mut self) -> Option<&Details> {
        let id = self.cursor_id()?;
        if self.det.as_ref().is_none_or(|d| d.id != id || d.tique != self.tiques) {
            self.det = Some(DetCache { id, tique: self.tiques, det: self.procs.details(id.0, id.1) });
        }
        self.det.as_ref()?.det.as_ref()
    }

    fn rebuild_view(&mut self, keep: Option<(i32, u64)>) {
        let filtro = self.filter.trim().to_lowercase();
        self.view.clear();
        for (i, p) in self.procs.list.iter().enumerate() {
            if p.kthread && !self.show_kthreads {
                continue;
            }
            if !filtro.is_empty() && !p.name.to_lowercase().contains(&filtro) {
                continue;
            }
            self.view.push(i);
        }
        let (list, ordem) = (&self.procs.list, self.ordem);
        self.view.sort_by(|a, b| ordem.cmp(&list[*a], &list[*b]));
        if !self.escolheu {
            self.cursor = 0;
        } else if let Some(pos) = keep.and_then(|id| self.view.iter().position(|i| (list[*i].pid, list[*i].start) == id)) {
            // o cursor continua no mesmo processo
            self.cursor = pos;
        } else {
            self.perdeu = true;
        }
        self.cursor = self.cursor.min(self.view.len().saturating_sub(1));
        self.ajusta_scroll();
    }

    fn visible(&self) -> usize {
        (self.table_rows.h.max(1)) as usize
    }

    fn cursor_visivel(&self) -> bool {
        (self.scroll..self.scroll + self.visible()).contains(&self.cursor)
    }

    fn clamp_scroll(&mut self) {
        let max = self.view.len().saturating_sub(self.visible());
        self.scroll = self.scroll.min(max);
    }

    /// Rola o mínimo para o cursor aparecer, se a rolagem o acompanha.
    fn ajusta_scroll(&mut self) {
        self.clamp_scroll();
        if self.segue {
            self.scroll = self.scroll.clamp((self.cursor + 1).saturating_sub(self.visible()), self.cursor);
        }
    }

    /// O desenho informa onde ficaram as linhas da tabela. A altura muda com o
    /// tamanho da janela e com a busca aberta, e a linha escolhida não pode sumir.
    pub fn set_table_rows(&mut self, rows: R) {
        self.table_rows = rows;
        self.ajusta_scroll();
    }

    fn move_cursor(&mut self, to: isize) {
        if self.view.is_empty() {
            return;
        }
        self.cursor = to.clamp(0, self.view.len() as isize - 1) as usize;
        self.escolheu = true;
        self.perdeu = false;
        self.segue = true;
        self.ajusta_scroll();
    }

    fn rolar(&mut self, linhas: isize) {
        self.scroll = self.scroll.saturating_add_signed(linhas);
        self.clamp_scroll();
        self.segue = self.cursor_visivel();
    }

    // ───────────── ordem da lista ─────────────
    fn ordenar(&mut self, ordem: Ordem) {
        let keep = self.cursor_id();
        self.ordem = ordem;
        self.rebuild_view(keep);
    }

    /// Próxima coluna, pulando as que não têm dado nenhum (PC sem GPU, por
    /// exemplo) e as que não couberam na tela.
    fn proxima_coluna(&mut self) {
        let n = Col::TODAS.len();
        let i = Col::TODAS.iter().position(|c| *c == self.ordem.col).unwrap_or(0);
        let tem = |c: &Col| *c == Col::Nome || self.procs.list.iter().any(|p| c.valor(p).is_some());
        let cabe = |c: &Col| self.header_hits.is_empty() || self.header_hits.iter().any(|(_, h)| h == c);
        if let Some(col) = (1..n).map(|k| Col::TODAS[(i + k) % n]).find(|c| tem(c) && cabe(c)) {
            self.ordenar(Ordem::de(col));
        }
    }

    fn inverter_ordem(&mut self) {
        self.ordenar(Ordem { desc: !self.ordem.desc, ..self.ordem });
    }

    pub fn set_tab(&mut self, tab: Tab) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        // senão as teclas continuariam indo para a busca, que nem aparece mais
        self.filter_focus = false;
        self.det_janela = false;
        self.sample_tab();
        if tab == Tab::Proc {
            self.refresh_procs();
            // essa leitura só serve de base (o CPU% de cada processo é a
            // diferença entre duas): a próxima vem daqui a 1 s, não 3 s
            self.procs_age = 2;
        }
    }

    // ───────────── avisos ─────────────
    pub fn notify(&mut self, text: impl Into<String>, sev: Sev) {
        self.toasts.push(Toast { text: text.into(), sev, until: Instant::now() + Duration::from_secs(3) });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
    }

    /// Próxima hora em que o laço principal precisa acordar mesmo sem tecla:
    /// um aviso vence ou é preciso conferir se um processo já saiu.
    pub fn next_toast_expiry(&self) -> Option<Instant> {
        let now = Instant::now();
        // depois do prazo (esperando outro diálogo fechar), basta o tick de 1 s
        let vigia = self.saindo.iter().any(|s| s.prazo > now).then(|| now + VIGIA);
        self.toasts.iter().map(|t| t.until).chain(vigia).min()
    }

    /// Tira os avisos vencidos e confere os processos que estão saindo.
    /// Devolve `true` se algo mudou na tela.
    pub fn expire_toasts(&mut self, now: Instant) -> bool {
        let n = self.toasts.len();
        self.toasts.retain(|t| t.until > now);
        let venceu = n != self.toasts.len();
        self.vigiar(now) || venceu
    }

    /// Avisa quando um processo fecha de verdade; se o prazo passou e ele
    /// continua vivo, oferece forçar. Nunca espera: só olha o pidfd.
    fn vigiar(&mut self, now: Instant) -> bool {
        let mut mudou = false;
        let mut fechou = false;
        // saiu sozinho com o "Forçar" aberto: a pergunta não faz mais sentido
        if let Some(d) = self.dialog.take_if(|d| d.forcar && saiu(d.pidfd.as_ref(), d.pid, d.start)) {
            self.notify(format!("{} ({}) encerrado", d.name, d.pid), Sev::Info);
            fechou = true;
        }
        for s in std::mem::take(&mut self.saindo) {
            if saiu(s.pidfd.as_ref(), s.pid, s.start) {
                self.toasts.retain(|t| t.text != s.aviso);
                let modo = if s.forcado { "encerrado à força" } else { "encerrado" };
                self.notify(format!("{} ({}) {modo}", s.name, s.pid), Sev::Info);
                fechou = true;
            } else if now < s.prazo {
                self.saindo.push(s);
            } else if s.forcado {
                self.notify(format!("{} ({}) ainda não saiu, nem à força", s.name, s.pid), Sev::Warn);
                mudou = true;
            } else if self.dialog.is_some() || self.filter_focus {
                // não atropela outra pergunta nem quem está digitando
                self.saindo.push(s);
            } else {
                // começa no "Não": o diálogo abre sozinho, e um Enter que já
                // estava a caminho não pode matar o processo
                self.dialog = Some(Dialog { pid: s.pid, name: s.name, yes: false, forcar: true, pidfd: s.pidfd, start: s.start });
                mudou = true;
            }
        }
        if fechou && self.tab == Tab::Proc {
            self.refresh_procs();
        }
        mudou || fechou
    }

    /// Recebe o resultado das threads do pkexec.
    pub fn drain_jobs(&mut self) -> bool {
        let mut any = false;
        while let Ok((text, sev)) = self.rx.try_recv() {
            self.pending = self.pending.saturating_sub(1);
            self.notify(text, sev);
            any = true;
        }
        if any && self.tab == Tab::Proc {
            self.refresh_procs();
        }
        any
    }

    // ───────────── ações ─────────────
    fn prioridade(&mut self, passo: isize) {
        if self.tab != Tab::Proc {
            return;
        }
        let Some(&i) = self.view.get(self.cursor) else { return };
        let p = &self.procs.list[i];
        let (pid, start, name) = (p.pid, p.start, p.name.clone());
        // sem escolha do usuário, a linha sob o cursor muda sozinha a cada atualização
        let escolhido = self.cursor_visivel() && self.escolheu && !self.perdeu;
        // mostra a linha e passa a acompanhar esse processo
        self.move_cursor(self.cursor as isize);
        if !escolhido {
            // aqui não há pergunta antes de agir: o primeiro toque só mostra quem é
            self.notify(format!("Selecionado: {name}. Aperte de novo para mudar a prioridade"), Sev::Info);
            return;
        }
        // a lista pode ter até 3 s: se o PID já é de outro processo, a
        // prioridade iria para ele (com o pkexec, até para um processo do root)
        if !procs::is_same(pid, start) {
            self.notify(format!("{name} já tinha fechado"), Sev::Info);
            self.refresh_procs();
            return;
        }
        let atual = match nice_de(pid) {
            Ok(v) => v,
            Err(e) => return self.prioridade_falhou(&name, e),
        };
        let Some((novo, nome_nivel)) = proximo_nivel(atual, passo) else {
            self.notify(format!("{} já está na prioridade {}", name, nivel_nome(atual).to_lowercase()), Sev::Info);
            return;
        };
        let ok_msg = format!("{}: prioridade {}", name, nome_nivel.to_lowercase());
        match mudar_nice(pid, atual, novo) {
            Ok(()) => {
                self.notify(ok_msg, Sev::Info);
                self.refresh_procs();
                return;
            }
            Err(libc::EPERM | libc::EACCES) => {}
            Err(e) => return self.prioridade_falhou(&name, e),
        }
        // O sistema negou: pede a senha pelo pkexec, numa thread, sem travar a
        // tela. Uma janela de cada vez: segurar a tecla abriria várias
        if self.pending > 0 {
            self.notify("Já há um pedido de senha aberto", Sev::Info);
            return;
        }
        self.notify("Mudar essa prioridade pede a senha…", Sev::Info);
        self.pending += 1;
        let tx = self.tx.clone();
        let pkexec = self.pkexec;
        std::thread::spawn(move || {
            let _ = std::process::Command::new(pkexec)
                .args(["renice", "-n", &novo.to_string(), "-p"])
                .args(
                    tids(pid).iter().filter(|t| **t == pid || nice_de(**t).is_ok_and(|n| falta_mudar(n, atual, novo))).map(i32::to_string),
                )
                .stdin(std::process::Stdio::null())
                .output();
            // o código de saída não serve: o renice falha se uma única thread
            // tiver acabado durante a senha. Vale o nice que o processo tem agora
            let msg = if !procs::is_same(pid, start) {
                // a janela de senha pode ficar aberta um bom tempo e o renice não
                // aceita pidfd: se o PID trocou de dono nesse meio-tempo, ao menos avisa
                (format!("{name} fechou durante a senha; o PID {pid} agora pode ser outro processo"), Sev::Warn)
            } else if nice_de(pid) != Ok(novo) {
                ("Prioridade não mudou (senha cancelada?)".to_string(), Sev::Warn)
            } else {
                // as criadas com a janela de senha aberta ficaram fora da lista
                match tids(pid).into_iter().filter(|t| nice_de(*t).is_ok_and(|n| falta_mudar(n, atual, novo))).count() {
                    0 => (ok_msg, Sev::Info),
                    n => (format!("{ok_msg} (menos {n} threads novas)"), Sev::Warn),
                }
            };
            let _ = tx.send(msg);
        });
    }

    fn prioridade_falhou(&mut self, name: &str, e: i32) {
        if e == libc::ESRCH {
            self.notify(format!("{name} já tinha fechado"), Sev::Info);
            self.refresh_procs();
        } else {
            let err = std::io::Error::from_raw_os_error(e);
            self.notify(format!("Não consegui mudar a prioridade de {name}: {err}"), Sev::Error);
        }
    }

    fn encerrar(&mut self) {
        if self.tab != Tab::Proc {
            return;
        }
        let Some(&i) = self.view.get(self.cursor) else { return };
        let p = &self.procs.list[i];
        let (pid, start, name) = (p.pid, p.start, p.name.clone());
        // mostra a linha, que pode ter saído da tela com a rodinha
        self.move_cursor(self.cursor as isize);
        // se falhar, ou o processo já saiu (a conferência abaixo avisa) ou o
        // kernel não tem pidfd (aí confere de novo na hora de encerrar)
        let pidfd = pidfd_open(pid).ok();
        // a lista pode ter até 3 s: confere que o PID ainda é o mesmo processo
        if !procs::is_same(pid, start) {
            self.notify(format!("{name} já tinha fechado"), Sev::Info);
            self.refresh_procs();
            return;
        }
        self.dialog = Some(Dialog { pid, name, yes: true, forcar: false, pidfd, start });
    }

    fn dialog_done(&mut self, ok: bool) {
        let Some(d) = self.dialog.take() else { return };
        if !ok {
            return;
        }
        let sinal = if d.forcar { libc::SIGKILL } else { libc::SIGTERM };
        let r = match &d.pidfd {
            Some(fd) => pidfd_kill(fd, sinal),
            None if procs::is_same(d.pid, d.start) => {
                // SAFETY: kill só recebe inteiros.
                if unsafe { libc::kill(d.pid, sinal) } == 0 { Ok(()) } else { Err(errno()) }
            }
            None => Err(libc::ESRCH),
        };
        match r {
            Ok(()) => {
                // o sinal é só um pedido: quem diz que o processo saiu é o vigiar()
                let aviso = if d.forcar {
                    format!("Forçando {} ({}) a encerrar…", d.name, d.pid)
                } else {
                    format!("Pedido para encerrar enviado a {} ({})", d.name, d.pid)
                };
                self.notify(aviso.clone(), Sev::Info);
                self.saindo.retain(|s| (s.pid, s.start) != (d.pid, d.start));
                self.saindo.push(Saindo {
                    pid: d.pid,
                    name: d.name,
                    pidfd: d.pidfd,
                    start: d.start,
                    prazo: Instant::now() + ESPERA,
                    forcado: d.forcar,
                    aviso,
                });
            }
            Err(libc::EPERM) => self.notify(format!("Sem permissão para encerrar {} (é do sistema/root)", d.name), Sev::Error),
            Err(libc::ESRCH) => self.notify(format!("{} já tinha fechado", d.name), Sev::Info),
            Err(e) => {
                let err = std::io::Error::from_raw_os_error(e);
                self.notify(format!("Não consegui encerrar {}: {err}", d.name), Sev::Error);
            }
        }
        self.refresh_procs();
    }

    fn close_filter(&mut self) {
        let keep = self.cursor_id();
        self.filter.clear();
        self.filter_open = false;
        self.filter_focus = false;
        self.rebuild_view(keep);
    }

    fn nav(&mut self, code: KeyCode) -> bool {
        if self.tab != Tab::Proc {
            return false;
        }
        let cur = self.cursor as isize;
        let page = self.visible() as isize;
        match code {
            KeyCode::Up => self.move_cursor(cur - 1),
            KeyCode::Down => self.move_cursor(cur + 1),
            KeyCode::PageUp => self.move_cursor(cur - page),
            KeyCode::PageDown => self.move_cursor(cur + page),
            KeyCode::Home => self.move_cursor(0),
            KeyCode::End => self.move_cursor(isize::MAX),
            _ => return false,
        }
        true
    }

    /// Devolve `true` quando é para sair.
    pub fn on_key(&mut self, k: KeyEvent) -> bool {
        if k.modifiers.contains(KeyModifiers::ALT) {
            // Esc e outra tecla que chegam juntas (ssh lento) viram "Alt+tecla":
            // sem separar, Esc e Enter no diálogo encerrariam o processo
            let sai = self.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            return sai || self.on_key(KeyEvent::new(k.code, k.modifiers - KeyModifiers::ALT));
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            return matches!(k.code, KeyCode::Char('c') | KeyCode::Char('q'));
        }
        if let Some(d) = &mut self.dialog {
            match k.code {
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => d.yes = !d.yes,
                KeyCode::Enter | KeyCode::Char(' ') => {
                    let ok = d.yes;
                    self.dialog_done(ok);
                }
                KeyCode::Esc => self.dialog_done(false),
                _ => {}
            }
            return false;
        }
        if self.ajuda {
            // qualquer tecla fecha; o q continua saindo, como o rodapé diz
            self.ajuda = false;
            return k.code == KeyCode::Char('q');
        }
        if self.filter_open && self.filter_focus {
            match k.code {
                KeyCode::Esc => self.close_filter(),
                KeyCode::Enter => self.filter_focus = false,
                KeyCode::Backspace => {
                    let keep = self.cursor_id();
                    self.filter.pop();
                    self.rebuild_view(keep);
                }
                KeyCode::Char(c) => {
                    let keep = self.cursor_id();
                    self.filter.push(c);
                    self.rebuild_view(keep);
                }
                other => {
                    self.nav(other);
                }
            }
            return false;
        }
        match k.code {
            KeyCode::Char('?') => self.ajuda = true,
            KeyCode::Esc if self.det_janela => self.det_janela = false,
            KeyCode::Enter if self.tab == Tab::Proc => {
                if self.compacto {
                    self.det_janela = !self.det_janela && !self.view.is_empty();
                } else {
                    self.det_painel = !self.det_painel;
                }
            }
            KeyCode::Esc if self.filter_open && self.tab == Tab::Proc => self.close_filter(),
            KeyCode::Char('1') => self.set_tab(Tab::Cpu),
            KeyCode::Char('2') => self.set_tab(Tab::Gpu),
            KeyCode::Char('3') => self.set_tab(Tab::Proc),
            KeyCode::Char('4') => self.set_tab(Tab::Disco),
            KeyCode::Char('/') => {
                self.set_tab(Tab::Proc);
                self.det_janela = false;
                self.filter_open = true;
                self.filter_focus = true;
            }
            KeyCode::Char('k') => self.encerrar(),
            KeyCode::Char('o') if self.tab == Tab::Proc => self.proxima_coluna(),
            KeyCode::Char('O') if self.tab == Tab::Proc => self.inverter_ordem(),
            KeyCode::Char('+') | KeyCode::Char('=') => self.prioridade(1),
            KeyCode::Char('-') => self.prioridade(-1),
            KeyCode::Char('t') if self.tab == Tab::Proc => {
                self.show_kthreads = !self.show_kthreads;
                self.notify(if self.show_kthreads { "Mostrando threads do kernel" } else { "Threads do kernel escondidas" }, Sev::Info);
                self.refresh_procs();
            }
            KeyCode::Char('q') => return true,
            other => {
                self.nav(other);
            }
        }
        false
    }

    /// Devolve `true` se algo mudou na tela.
    pub fn on_mouse(&mut self, m: MouseEvent) -> bool {
        let (x, y) = (m.column as i32, m.row as i32);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.dialog.is_some() {
                    if self.dialog_hits[0].contains(x, y) {
                        self.dialog_done(true);
                    } else if self.dialog_hits[1].contains(x, y) {
                        self.dialog_done(false);
                    }
                    return true;
                }
                if std::mem::take(&mut self.ajuda) || std::mem::take(&mut self.det_janela) {
                    return true;
                }
                if let Some((_, tab)) = self.tab_hits.iter().find(|(r, _)| r.contains(x, y)) {
                    let tab = *tab;
                    self.set_tab(tab);
                    return true;
                }
                if self.tab == Tab::Proc
                    && let Some(&(_, col)) = self.header_hits.iter().find(|(r, _)| r.contains(x, y))
                {
                    if col == self.ordem.col {
                        self.inverter_ordem();
                    } else {
                        self.ordenar(Ordem::de(col));
                    }
                    return true;
                }
                if self.tab == Tab::Proc && self.table_rows.contains(x, y) {
                    let row = self.scroll + (y - self.table_rows.y) as usize;
                    if row < self.view.len() {
                        self.move_cursor(row as isize);
                        self.filter_focus = false;
                    }
                    return true;
                }
                false
            }
            MouseEventKind::ScrollUp if self.tab == Tab::Proc && self.dialog.is_none() && !self.ajuda => {
                self.rolar(-3);
                true
            }
            MouseEventKind::ScrollDown if self.tab == Tab::Proc && self.dialog.is_none() && !self.ajuda => {
                self.rolar(3);
                true
            }
            _ => false,
        }
    }
}

fn push(h: &mut VecDeque<f64>, v: Option<f64>) {
    if h.len() == HIST {
        h.pop_front();
    }
    h.push_back(v.unwrap_or(f64::NAN));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nivel_nome_arredonda_para_o_degrau_de_baixo() {
        assert_eq!(nivel_nome(0), "Normal");
        assert_eq!(nivel_nome(5), "Normal");
        assert_eq!(nivel_nome(19), "Baixa");
        assert_eq!(nivel_nome(-3), "Acima do normal");
        assert_eq!(nivel_nome(-20), "Muito alta");
    }

    #[test]
    fn proximo_nivel_sobe_e_desce_um_degrau() {
        assert_eq!(proximo_nivel(0, 1), Some((-5, "Acima do normal")));
        assert_eq!(proximo_nivel(0, -1), Some((10, "Abaixo do normal")));
        // fora da escada: sempre muda o nome que aparece na coluna
        assert_eq!(proximo_nivel(-4, 1), Some((-10, "Alta")));
        assert_eq!(proximo_nivel(17, -1), Some((19, "Baixa")));
        assert_eq!(proximo_nivel(18, -1), Some((19, "Baixa")));
        assert_eq!(proximo_nivel(5, -1), Some((10, "Abaixo do normal")));
        assert_eq!(proximo_nivel(5, 1), Some((-5, "Acima do normal")));
        assert_eq!(proximo_nivel(-1, -1), Some((0, "Normal")));
        assert_eq!(proximo_nivel(19, -1), None);
        assert_eq!(proximo_nivel(-15, 1), None);
        assert_eq!(proximo_nivel(-20, 1), None);
    }

    // ───────────── lista de processos ─────────────
    fn proc(pid: i32, name: &str, cpu: f64, rss: u64) -> Proc {
        Proc {
            pid,
            start: pid as u64,
            name: name.into(),
            cpu,
            rss,
            nice: 0,
            threads: 1,
            uid: None,
            rank: procs::Rank::SegundoPlano,
            kthread: false,
            disk_rd: None,
            disk_wr: None,
            gpu: None,
            vram: None,
        }
    }

    /// App na aba Processos com `n` processos (PID 100, 101…, CPU caindo) e tabela de `h` linhas.
    fn app(n: i32, h: i32) -> App {
        let mut a = App::new();
        a.tab = Tab::Proc;
        a.pkexec = "false";
        a.procs.list = (0..n).map(|i| proc(100 + i, &format!("p{i:02}"), (n - i) as f64, i as u64)).collect();
        a.rebuild_view(None);
        a.set_table_rows(R::new(0, 10, 80, h));
        a
    }

    fn ordem_pids(a: &App) -> Vec<i32> {
        a.view.iter().map(|i| a.procs.list[*i].pid).collect()
    }

    fn pid_cursor(a: &App) -> i32 {
        a.cursor_id().unwrap().0
    }

    fn tecla(a: &mut App, c: KeyCode) -> bool {
        a.on_key(KeyEvent::new(c, KeyModifiers::NONE))
    }

    fn mouse(a: &mut App, kind: MouseEventKind, x: u16, y: u16) -> bool {
        a.on_mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE })
    }

    #[test]
    fn ordena_por_coluna_e_inverte() {
        let mut a = app(0, 10);
        a.procs.list = vec![proc(1, "b", 5.0, 30), proc(9, "A", 5.0, 10), proc(3, "c", 9.0, 20)];
        a.rebuild_view(None);
        // CPU, maior primeiro; empate pela memória
        assert_eq!(a.ordem, Ordem { col: Col::Cpu, desc: true });
        assert_eq!(ordem_pids(&a), [3, 1, 9]);
        tecla(&mut a, KeyCode::Char('o'));
        assert_eq!((a.ordem.col, ordem_pids(&a)), (Col::Mem, vec![1, 3, 9]));
        tecla(&mut a, KeyCode::Char('O'));
        assert_eq!(ordem_pids(&a), [9, 3, 1]);
        // disco e GPU sem nenhum dado são pulados; nome não liga para maiúscula
        tecla(&mut a, KeyCode::Char('o'));
        assert_eq!((a.ordem.col, ordem_pids(&a)), (Col::Nome, vec![9, 1, 3]));
        tecla(&mut a, KeyCode::Char('o'));
        assert_eq!((a.ordem.col, ordem_pids(&a)), (Col::Pid, vec![1, 3, 9]));
        tecla(&mut a, KeyCode::Char('o'));
        assert_eq!(a.ordem, Ordem { col: Col::Cpu, desc: true });
    }

    #[test]
    fn clique_no_cabecalho_ordena_e_o_segundo_inverte() {
        let mut a = app(3, 10);
        a.header_hits = vec![(R::new(0, 9, 10, 1), Col::Pid)];
        let clique = MouseEventKind::Down(MouseButton::Left);
        assert!(mouse(&mut a, clique, 5, 9));
        assert_eq!(a.ordem, Ordem { col: Col::Pid, desc: false });
        mouse(&mut a, clique, 5, 9);
        assert_eq!(a.ordem, Ordem { col: Col::Pid, desc: true });
        assert_eq!(ordem_pids(&a), [102, 101, 100]);
    }

    #[test]
    fn cursor_fica_no_topo_ate_o_usuario_escolher_e_depois_segue_o_processo() {
        let mut a = app(30, 10);
        a.procs.list[0].cpu = 0.0; // o primeiro cai para o fim
        let id = a.cursor_id();
        a.rebuild_view(id);
        assert_eq!((a.cursor, a.scroll, pid_cursor(&a)), (0, 0, 101));
        // escolheu uma linha: acompanha o processo e a rolagem vai junto
        tecla(&mut a, KeyCode::Down);
        assert_eq!(pid_cursor(&a), 102);
        a.procs.list[2].cpu = -1.0;
        let id = a.cursor_id();
        a.rebuild_view(id);
        assert_eq!((a.cursor, pid_cursor(&a), a.scroll), (29, 102, 20));
    }

    #[test]
    fn tabela_menor_nao_esconde_a_linha_escolhida() {
        let mut a = app(30, 10);
        for _ in 0..9 {
            tecla(&mut a, KeyCode::Down);
        }
        assert_eq!((a.cursor, a.scroll), (9, 0));
        a.set_table_rows(R::new(0, 14, 80, 6)); // abriu a busca
        assert!(a.cursor_visivel());
        a.set_table_rows(R::default()); // sem espaço para nenhuma linha
        a.set_table_rows(R::new(0, 10, 80, 10));
        assert!(a.cursor_visivel());
    }

    #[test]
    fn rodinha_solta_o_cursor_e_a_acao_traz_de_volta() {
        let mut a = app(40, 10);
        for _ in 0..5 {
            mouse(&mut a, MouseEventKind::ScrollDown, 1, 12);
        }
        assert_eq!((a.cursor, a.scroll), (0, 15));
        // a atualização e o redesenho não puxam a tela de volta
        let id = a.cursor_id();
        a.rebuild_view(id);
        a.set_table_rows(R::new(0, 10, 80, 10));
        assert_eq!(a.scroll, 15);
        // '-' com a linha fora da tela só mostra quem é (o PID 100 nem é tocado)
        tecla(&mut a, KeyCode::Char('-'));
        assert_eq!((a.scroll, a.cursor), (0, 0));
        assert!(a.toasts[0].text.starts_with("Selecionado: p00"));
        assert_eq!(a.toasts.len(), 1);
        // a rodinha não passa do fim
        for _ in 0..50 {
            mouse(&mut a, MouseEventKind::ScrollDown, 1, 12);
        }
        assert_eq!(a.scroll, 30);
    }

    #[test]
    fn prioridade_nao_age_em_processo_que_o_usuario_nao_escolheu() {
        let selecionado = |a: &App, nome: &str| a.toasts.last().unwrap().text.starts_with(&format!("Selecionado: {nome}"));
        // ninguém escolheu ainda: o primeiro da lista muda sozinho
        let mut a = app(5, 10);
        tecla(&mut a, KeyCode::Char('-'));
        assert!(selecionado(&a, "p00"));
        // o escolhido fechou e o cursor caiu no vizinho
        let mut a = app(5, 10);
        tecla(&mut a, KeyCode::Down);
        let id = a.cursor_id();
        a.procs.list.remove(1);
        a.rebuild_view(id);
        let id = a.cursor_id();
        a.rebuild_view(id); // outra atualização não conta como escolha
        tecla(&mut a, KeyCode::Char('-'));
        assert!(selecionado(&a, "p02"));
        // a busca escondeu todos e foi limpa: o cursor volta para o primeiro
        let mut a = app(5, 10);
        tecla(&mut a, KeyCode::Down);
        for c in [KeyCode::Char('/'), KeyCode::Char('z'), KeyCode::Esc, KeyCode::Char('-')] {
            tecla(&mut a, c);
        }
        assert_eq!(a.toasts.len(), 1);
        assert!(selecionado(&a, "p00"));
        // agora sim foi escolhido (o PID de teste não existe: só avisa)
        tecla(&mut a, KeyCode::Char('-'));
        assert!(!selecionado(&a, "p00"));
    }

    #[test]
    fn lista_vazia_nao_quebra() {
        let mut a = app(0, 5);
        for c in ['k', '+', '-', 'o', 'O'] {
            tecla(&mut a, KeyCode::Char(c));
        }
        for c in [KeyCode::Up, KeyCode::End, KeyCode::PageDown] {
            tecla(&mut a, c);
        }
        assert_eq!((a.cursor, a.scroll), (0, 0));
        assert!(a.dialog.is_none());
    }

    #[test]
    fn trocar_de_aba_pelo_mouse_tira_o_foco_da_busca() {
        let mut a = app(3, 5);
        tecla(&mut a, KeyCode::Char('/'));
        tecla(&mut a, KeyCode::Char('p'));
        a.tab_hits = vec![(R::new(0, 0, 5, 2), Tab::Cpu)];
        mouse(&mut a, MouseEventKind::Down(MouseButton::Left), 1, 0);
        assert!(a.tab == Tab::Cpu);
        assert!(tecla(&mut a, KeyCode::Char('q')), "o q tem que sair");
        assert_eq!(a.filter, "p");
    }

    // ───────────── ações em processos de verdade (só os que o teste abriu) ─────────────
    use std::process::{Child, Command, Stdio};

    fn mata(mut f: Child) {
        let _ = f.kill();
        let _ = f.wait();
    }

    /// Deixa só o processo `pid` na lista, sob o cursor.
    fn so_este(pid: i32) -> App {
        let mut a = app(0, 5);
        let mut p = proc(pid, "alvo", 1.0, 1);
        p.start = procs::start_time(pid).unwrap();
        a.procs.list = vec![p];
        a.rebuild_view(None);
        a.move_cursor(0); // escolhido pelo usuário
        a
    }

    fn espera(a: &mut App, now: impl Fn() -> Instant, ate: impl Fn(&App) -> bool) {
        for _ in 0..200 {
            a.expire_toasts(now());
            a.drain_jobs();
            if ate(a) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("não aconteceu; avisos: {:?}", a.toasts.iter().map(|t| &t.text).collect::<Vec<_>>());
    }

    fn tem_aviso(a: &App, t: &str) -> bool {
        a.toasts.iter().any(|x| x.text.contains(t))
    }

    #[test]
    fn mudar_nice_pega_todas_as_threads() {
        // num processo à parte: mudar o nice deste aqui atrapalharia os outros testes
        let codigo = "import threading,time\nfor _ in range(3): threading.Thread(target=time.sleep,args=(30,),daemon=True).start()\nprint('ok',flush=True)\ntime.sleep(30)";
        let Ok(mut f) = Command::new("python3").args(["-c", codigo]).stdout(Stdio::piped()).spawn() else { return };
        let mut b = [0; 2];
        std::io::Read::read_exact(f.stdout.as_mut().unwrap(), &mut b).unwrap();
        let pid = f.id() as i32;
        // uma já está mais baixa que o pedido: fica como está, e não é erro
        let baixa = tids(pid)[1];
        // SAFETY: setpriority só recebe inteiros.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, baixa as libc::id_t, 19) };
        let meio = (mudar_nice(pid, 0, 10), nice_de(pid), nice_de(baixa));
        let r = mudar_nice(pid, 10, 19);
        let nices: Vec<_> = tids(pid).into_iter().map(nice_de).collect();
        mata(f);
        assert_eq!(meio, (Ok(()), Ok(10), Ok(19)));
        assert_eq!(r, Ok(()));
        assert_eq!(nices, [Ok(19); 4]);
        assert_eq!(mudar_nice(pid, 10, 19), Err(libc::ESRCH));
    }

    #[test]
    fn pedido_de_senha_e_um_de_cada_vez() {
        // SAFETY: geteuid não tem pré-condições.
        if unsafe { libc::geteuid() } == 0 {
            return; // como root nunca pede senha
        }
        let f = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = f.id() as i32;
        // nice 19: subir sempre exige permissão
        mudar_nice(pid, 0, 19).unwrap();
        let mut a = so_este(pid);
        a.pending = 1;
        tecla(&mut a, KeyCode::Char('+'));
        let (n, aviso) = (a.pending, tem_aviso(&a, "Já há um pedido de senha aberto"));
        // sem outro aberto, pede ("false" no lugar do pkexec = senha cancelada)
        a.pending = 0;
        tecla(&mut a, KeyCode::Char('+'));
        espera(&mut a, Instant::now, |a| tem_aviso(a, "Prioridade não mudou"));
        mata(f);
        assert_eq!((n, aviso, a.pending), (1, true, 0));
    }

    #[test]
    fn encerrar_so_diz_encerrado_quando_o_processo_sai() {
        let f = Command::new("sleep").arg("30").spawn().unwrap();
        let mut a = so_este(f.id() as i32);
        tecla(&mut a, KeyCode::Char('k'));
        a.tab = Tab::Cpu; // para não reler a lista de verdade
        tecla(&mut a, KeyCode::Enter);
        assert!(tem_aviso(&a, "Pedido para encerrar enviado a alvo"));
        assert!(!tem_aviso(&a, "encerrado"));
        assert!(a.next_toast_expiry().unwrap() <= Instant::now() + VIGIA);
        espera(&mut a, Instant::now, |a| tem_aviso(a, "encerrado"));
        assert!(!tem_aviso(&a, "Pedido"));
        assert!(a.saindo.is_empty() && a.dialog.is_none());
        mata(f);
    }

    #[test]
    fn esc_e_enter_juntos_cancelam_a_pergunta() {
        let mut f = Command::new("sleep").arg("30").spawn().unwrap();
        let mut a = so_este(f.id() as i32);
        tecla(&mut a, KeyCode::Char('k'));
        a.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(a.dialog.is_none() && a.saindo.is_empty() && f.try_wait().unwrap().is_none());
        mata(f);
    }

    #[test]
    fn quem_ignora_o_pedido_pode_ser_forcado() {
        let mut f =
            Command::new("sh").args(["-c", "trap '' TERM; echo ok; while :; do sleep 1; done"]).stdout(Stdio::piped()).spawn().unwrap();
        let mut b = [0; 2];
        std::io::Read::read_exact(f.stdout.as_mut().unwrap(), &mut b).unwrap();
        let mut a = so_este(f.id() as i32);
        tecla(&mut a, KeyCode::Char('k'));
        a.tab = Tab::Cpu;
        tecla(&mut a, KeyCode::Enter);
        a.expire_toasts(Instant::now());
        assert!(a.dialog.is_none());
        // passado o prazo: não interrompe quem digita, e depois oferece forçar
        let tarde = || Instant::now() + ESPERA;
        a.filter_focus = true;
        a.expire_toasts(tarde());
        assert!(a.dialog.is_none());
        a.filter_focus = false;
        a.expire_toasts(tarde());
        let d = a.dialog.as_ref().unwrap();
        assert!(d.forcar && !d.yes);
        tecla(&mut a, KeyCode::Left);
        tecla(&mut a, KeyCode::Enter);
        espera(&mut a, Instant::now, |a| tem_aviso(a, "encerrado à força"));
        mata(f);
    }
}
