//! Lista de processos: só /proc/PID/stat a cada atualização; uid e nome
//! completo ficam em cache por processo. O /proc/PID/io só se lê dos processos
//! que deixam (os do próprio usuário).
use super::gpu::GpuProc;
use crate::util::{limpa, read_into, read_limited, round1, unescape};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt::Write as _;
use std::str::{FromStr, SplitAsciiWhitespace};
use std::time::Instant;

/// Grupo do processo na lista (a ordem das variantes é a ordem na tela).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    /// CPU ≥ 50% de um núcleo ou RAM ≥ 10%
    Pesado,
    /// usando CPU agora ou na fila para rodar
    Ativo,
    SegundoPlano,
}

impl Rank {
    pub fn of(cpu: f64, memp: f64, state: u8) -> Rank {
        if cpu >= 50.0 || memp >= 10.0 {
            Rank::Pesado
        } else if cpu >= 0.5 || state == b'R' {
            Rank::Ativo
        } else {
            Rank::SegundoPlano
        }
    }
}

pub struct Proc {
    pub pid: i32,
    /// momento em que o processo nasceu (em ticks desde o boot): junto com o
    /// PID, identifica o processo mesmo que o número seja reaproveitado
    pub start: u64,
    pub name: String,
    pub cpu: f64,
    pub rss: u64,
    pub nice: i32,
    pub threads: u32,
    /// `None` quando não deu para ler o dono (o processo acabou de sair, etc.)
    pub uid: Option<u32>,
    pub rank: Rank,
    /// thread do kernel (e não um processo comum)
    pub kthread: bool,
    /// bytes/s lidos e gravados no disco de verdade. `None` se não dá para ler
    /// (processo de outro usuário) ou se só há uma leitura
    pub disk_rd: Option<f64>,
    pub disk_wr: Option<f64>,
    /// % da GPU e bytes de VRAM; preenchidos por [`Procs::set_gpu`]. `None` se
    /// o processo não usa a placa ou não dá para ler
    pub gpu: Option<f64>,
    pub vram: Option<u64>,
}

impl Proc {
    /// leitura + gravação, em bytes/s
    pub fn disk(&self) -> Option<f64> {
        Some(self.disk_rd? + self.disk_wr?)
    }
}

/// Nome do estado (a letra no /proc: R, S, D, T, Z, I…) para mostrar.
pub fn state_name(state: u8) -> &'static str {
    match state {
        b'R' => "rodando",
        b'S' => "dormindo",
        b'D' => "esperando o disco",
        b'T' => "pausado",
        b't' => "em depuração",
        b'Z' => "zumbi",
        b'I' => "ocioso",
        b'X' | b'x' => "encerrado",
        _ => "desconhecido",
    }
}

/// Campos de /proc/PID/stat que o AeroTop usa.
#[derive(Debug, PartialEq, Eq)]
pub struct Stat<'a> {
    pub comm: &'a str,
    pub state: u8,
    pub ppid: i32,
    /// flag PF_KTHREAD: vale também em container, onde o PID 2 é um processo comum
    pub kthread: bool,
    /// utime + stime
    pub ticks: u64,
    pub nice: i32,
    pub threads: u32,
    pub start: u64,
    pub rss_pages: u64,
}

const PF_KTHREAD: u32 = 0x0020_0000;

fn field<T: FromStr + Default>(it: &mut SplitAsciiWhitespace<'_>, skip: usize) -> T {
    it.nth(skip).and_then(|v| v.parse().ok()).unwrap_or_default()
}

/// Lê uma linha de /proc/PID/stat. O nome (campo 2) fica entre parênteses e
/// pode ter espaços e parênteses, por isso o fim dele é o último `)`.
pub fn parse_stat(b: &str) -> Option<Stat<'_>> {
    let (l, r) = (b.find('(')?, b.rfind(')')?);
    if r < l {
        return None;
    }
    let mut it = b[r + 1..].split_ascii_whitespace();
    // campos contados a partir do 3 (state); ver `man 5 proc_pid_stat`
    let state = it.next().map_or(b'?', |s| s.as_bytes()[0]);
    let ppid = field(&mut it, 0); // 4
    let flags: u32 = field(&mut it, 4); // 9
    let utime: u64 = field(&mut it, 4); // 14
    let stime: u64 = field(&mut it, 0); // 15
    let nice = field(&mut it, 3); // 19
    let threads = field(&mut it, 0); // 20
    let start = field(&mut it, 1); // 22
    let rss_pages = field(&mut it, 1); // 24
    Some(Stat { comm: &b[l + 1..r], state, ppid, kthread: flags & PF_KTHREAD != 0, ticks: utime + stime, nice, threads, start, rss_pages })
}

/// Momento de nascimento do processo `pid` agora (ver [`Proc::start`]).
pub fn start_time(pid: i32) -> Option<u64> {
    let mut buf = String::new();
    read_into(&format!("/proc/{pid}/stat"), &mut buf).then_some(())?;
    parse_stat(&buf).map(|s| s.start)
}

/// O `pid` ainda é o processo que nasceu em `start`, e não outro que
/// reaproveitou o número (ou nenhum, se já saiu)?
pub fn is_same(pid: i32, start: u64) -> bool {
    start_time(pid) == Some(start)
}

/// Uso de CPU em % de um núcleo: `ticks` de CPU gastos em `dt` segundos.
fn cpu_pct(ticks: u64, dt: f64, clk: f64) -> f64 {
    if dt > 0.0 { round1(ticks as f64 / (dt * clk) * 100.0) } else { 0.0 }
}

struct Known {
    start: u64,
    ticks: u64,
    cpu: f64,
    uid: Option<u32>,
    ext: Option<(String, String)>, // (comm cortado, nome completo)
    io: Io,
    stamp: u64,
}

/// Bytes lidos e gravados no disco por um processo desde que nasceu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IoBytes {
    rd: u64,
    wr: u64,
}

/// O que se sabe do /proc/PID/io de um processo.
#[derive(Default)]
struct Io {
    prev: Option<IoBytes>,
    /// (leitura, gravação) em B/s
    rate: Option<(f64, f64)>,
    /// o kernel negou: não tenta de novo a cada leitura
    denied: bool,
}

/// read_bytes e write_bytes contam só o que foi ao disco (rchar e wchar
/// incluem o cache e os pipes).
fn parse_io(txt: &str) -> Option<IoBytes> {
    let v = |k: &str| txt.lines().find_map(|l| l.strip_prefix(k))?.trim().parse().ok();
    Some(IoBytes { rd: v("read_bytes:")?, wr: v("write_bytes:")? })
}

impl Io {
    /// `dt` = segundos desde a leitura anterior; `None` se ela não serve de base.
    fn update(&mut self, cur: Option<IoBytes>, dt: Option<f64>) {
        self.denied = cur.is_none();
        let par = self.prev.zip(cur).zip(dt.filter(|d| *d > 0.0));
        self.rate = par.and_then(|((p, c), dt)| Some((c.rd.checked_sub(p.rd)? as f64 / dt, c.wr.checked_sub(p.wr)? as f64 / dt)));
        self.prev = cur;
    }
}

pub struct Procs {
    known: HashMap<i32, Known>,
    pub list: Vec<Proc>,
    pub users: HashMap<u32, String>,
    last: Option<Instant>,
    stamp: u64,
    clk: f64,
    page: u64,
    buf: String,
    buf2: String,
    path: String,
}

/// uid real, da linha `Uid:` de um /proc/PID/status
fn parse_uid(status: &str) -> Option<u32> {
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    line.split_ascii_whitespace().next()?.parse().ok()
}

fn read_uid(pid: i32, path: &mut String, buf: &mut String) -> Option<u32> {
    path.clear();
    let _ = write!(path, "/proc/{pid}/status");
    if read_into(path, buf) { parse_uid(buf) } else { None }
}

fn read_io(pid: i32, path: &mut String, buf: &mut String) -> Option<IoBytes> {
    path.clear();
    let _ = write!(path, "/proc/{pid}/io");
    if read_into(path, buf) { parse_io(buf) } else { None }
}

/// Como o psutil: se o nome veio cortado em 15 letras, tenta completar pelo cmdline.
fn full_name(pid: i32, comm: &str, path: &mut String) -> String {
    path.clear();
    let _ = write!(path, "/proc/{pid}/cmdline");
    let mut cmd = String::new();
    // a linha de comando pode ter megabytes; o nome está no começo
    if read_limited(path, &mut cmd, 4096)
        && let Some(n) = complete_name(comm, &cmd)
    {
        return n;
    }
    comm.to_string()
}

fn complete_name(comm: &str, cmdline: &str) -> Option<String> {
    let base = cmdline.split('\0').next()?.rsplit('/').next()?;
    // o corte em 15 bytes pode cair no meio de uma letra acentuada, que chega
    // aqui como U+FFFD
    let comm = comm.trim_end_matches('\u{FFFD}');
    (!comm.is_empty() && base.starts_with(comm)).then(|| base.to_string())
}

fn user_name(uid: u32) -> String {
    // SAFETY: getpwuid devolve ponteiro para área estática; só é chamado na thread principal.
    unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() || (*pw).pw_name.is_null() {
            return uid.to_string();
        }
        std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
    }
}

impl Procs {
    pub fn new() -> Self {
        // SAFETY: sysconf não tem pré-condições.
        let (clk, page) = unsafe { (libc::sysconf(libc::_SC_CLK_TCK), libc::sysconf(libc::_SC_PAGESIZE)) };
        Procs {
            known: HashMap::new(),
            list: Vec::new(),
            users: HashMap::new(),
            last: None,
            stamp: 0,
            clk: if clk > 0 { clk as f64 } else { 100.0 },
            page: if page > 0 { page as u64 } else { 4096 },
            buf: String::new(),
            buf2: String::new(),
            path: String::new(),
        }
    }

    /// Relê a lista. Devolve `false` quando o CPU% não foi recalculado (leitura
    /// colada na anterior, ou a primeira de todas, que só serve de base).
    pub fn update(&mut self, total_ram: u64) -> bool {
        let now = Instant::now();
        let dt = self.last.map(|t| now.duration_since(t).as_secs_f64());
        // atualização logo depois da anterior: mantém o CPU% já calculado
        let quick = dt.is_some_and(|d| d < 0.5);
        if !quick {
            self.last = Some(now);
        }
        // muito tempo desde a anterior (a aba estava fechada): a média seria
        // velha, então essa leitura só vira base
        let dt = dt.filter(|d| *d <= 5.0);
        self.stamp += 1;
        let stamp = self.stamp;
        let refresh_uid = stamp.is_multiple_of(10);
        self.list.clear();
        let Ok(rd) = std::fs::read_dir("/proc") else { return false };
        for e in rd.flatten() {
            let fname = e.file_name();
            let Some(pid) = fname.to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
            self.path.clear();
            let _ = write!(self.path, "/proc/{pid}/stat");
            if !read_into(&self.path, &mut self.buf) {
                continue;
            }
            let Some(st) = parse_stat(&self.buf) else { continue };

            let k = match self.known.entry(pid) {
                Entry::Occupied(o) if o.get().start == st.start => {
                    let k = o.into_mut();
                    if !quick {
                        k.cpu = cpu_pct(st.ticks.saturating_sub(k.ticks), dt.unwrap_or(0.0), self.clk);
                        k.ticks = st.ticks;
                        // de vez em quando tenta de novo (o dono pode ter mudado)
                        if !st.kthread && (!k.io.denied || refresh_uid) {
                            let io = read_io(pid, &mut self.path, &mut self.buf2);
                            k.io.update(io, dt);
                        }
                    }
                    if refresh_uid {
                        k.uid = read_uid(pid, &mut self.path, &mut self.buf2).or(k.uid);
                    }
                    k
                }
                // processo novo (ou PID reaproveitado por outro processo)
                e => {
                    let uid = read_uid(pid, &mut self.path, &mut self.buf2);
                    let mut io = Io::default();
                    if !st.kthread {
                        io.update(read_io(pid, &mut self.path, &mut self.buf2), None);
                    }
                    let k = Known { start: st.start, ticks: st.ticks, cpu: 0.0, uid, ext: None, io, stamp };
                    match e {
                        Entry::Occupied(mut o) => {
                            o.insert(k);
                            o.into_mut()
                        }
                        Entry::Vacant(v) => v.insert(k),
                    }
                }
            };
            k.stamp = stamp;
            let comm = st.comm;
            let name = if comm.len() >= 15 {
                match &k.ext {
                    Some((c, full)) if c == comm => full.clone(),
                    _ => {
                        let full = full_name(pid, comm, &mut self.path);
                        k.ext = Some((comm.to_string(), full.clone()));
                        full
                    }
                }
            } else {
                comm.to_string()
            };
            let (cpu, uid) = (k.cpu, k.uid);
            let (disk_rd, disk_wr) = k.io.rate.unzip();
            let rss = st.rss_pages * self.page;
            let memp = if total_ram > 0 { 100.0 * rss as f64 / total_ram as f64 } else { 0.0 };
            if let Some(uid) = uid {
                self.users.entry(uid).or_insert_with(|| user_name(uid));
            }
            self.list.push(Proc {
                pid,
                start: st.start,
                name,
                cpu,
                rss,
                nice: st.nice,
                threads: st.threads,
                uid,
                rank: Rank::of(cpu, memp, st.state),
                kthread: st.kthread,
                disk_rd,
                disk_wr,
                gpu: None,
                vram: None,
            });
        }
        self.known.retain(|_, k| k.stamp == stamp);
        dt.is_some() && !quick
    }

    /// Põe em cada processo o uso da GPU medido em `Gpu::by_pid`. Chamar depois
    /// de [`Procs::update`], que recria a lista sem ele.
    pub fn set_gpu(&mut self, by_pid: &HashMap<i32, GpuProc>) {
        for p in &mut self.list {
            let g = by_pid.get(&p.pid);
            p.gpu = g.and_then(|g| g.pct);
            p.vram = g.and_then(|g| g.vram);
        }
    }

    /// Dados que não estão na lista, lidos na hora só para o processo escolhido.
    /// `None` se ele já saiu (ou se o PID agora é de outro: `start` confere).
    pub fn details(&self, pid: i32, start: u64) -> Option<Details> {
        let mut b = String::new();
        read_into(&format!("/proc/{pid}/stat"), &mut b).then_some(())?;
        let st = parse_stat(&b).filter(|s| s.start == start)?;
        let (ppid, state, ticks) = (st.ppid, st.state, st.ticks);
        let mut le = |f: &str| read_limited(&format!("/proc/{pid}/{f}"), &mut b, CMD_MAX).then(|| b.clone());
        let status = le("status");
        let io = le("io").and_then(|t| parse_io(&t));
        Some(Details {
            pid,
            ppid,
            parent: self.list.iter().find(|p| p.pid == ppid).map(|p| limpa(&p.name)),
            state,
            cmdline: cmdline(pid),
            exe: std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| limpa(&p.to_string_lossy())),
            started: boot_time().map(|t| t + (start as f64 / self.clk) as i64),
            cpu_secs: ticks as f64 / self.clk,
            swap: status.as_deref().and_then(|s| status_kb(s, "VmSwap:")),
            rss_peak: status.as_deref().and_then(|s| status_kb(s, "VmHWM:")),
            read_bytes: io.map(|i| i.rd),
            write_bytes: io.map(|i| i.wr),
            origin: le("cgroup").and_then(|t| cgroup_origin(&t)),
        })
    }
}

/// Teto do que se lê da linha de comando (há programas com megabytes nela).
const CMD_MAX: u64 = 16 << 10;

/// Detalhes de um processo. O que não dá para ler fica `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct Details {
    pub pid: i32,
    pub ppid: i32,
    /// nome do pai, se estiver na lista
    pub parent: Option<String>,
    pub state: u8,
    /// argumentos separados por espaço, sem caracteres de controle
    pub cmdline: Option<String>,
    pub exe: Option<String>,
    /// início, em segundos desde 1970; ver `util::fmt_start`
    pub started: Option<i64>,
    /// tempo de CPU gasto, em segundos
    pub cpu_secs: f64,
    /// bytes
    pub swap: Option<u64>,
    /// maior uso de RAM até agora, em bytes
    pub rss_peak: Option<u64>,
    /// bytes lidos e gravados no disco desde o início
    pub read_bytes: Option<u64>,
    pub write_bytes: Option<u64>,
    /// unidade do systemd de onde ele veio: "session-2", "NetworkManager"
    pub origin: Option<String>,
}

/// Instante do boot (linha `btime` do /proc/stat), em segundos desde 1970.
fn boot_time() -> Option<i64> {
    let mut b = String::new();
    read_into("/proc/stat", &mut b).then_some(())?;
    b.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()
}

/// Linha de comando inteira do processo; `None` nas threads do kernel e nos zumbis.
pub fn cmdline(pid: i32) -> Option<String> {
    let mut b = String::new();
    read_limited(&format!("/proc/{pid}/cmdline"), &mut b, CMD_MAX).then_some(())?;
    clean_cmdline(&b)
}

/// "VmSwap:     3072 kB" → bytes
fn status_kb(status: &str, key: &str) -> Option<u64> {
    let v = status.lines().find_map(|l| l.strip_prefix(key))?;
    v.split_ascii_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024)
}

/// Os argumentos vêm separados por \0 e podem ter qualquer coisa dentro.
fn clean_cmdline(raw: &str) -> Option<String> {
    let v = limpa(&raw.trim_end_matches('\0').replace('\0', " "));
    let v = v.trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// Unidade do systemd em /proc/PID/cgroup, sem o final:
/// "0::/user.slice/user-1000.slice/session-2.scope" → "session-2"
fn cgroup_origin(txt: &str) -> Option<String> {
    let caminho = |l: &str| Some(l.splitn(3, ':').nth(2)?.to_string());
    // cgroup v2 ("0::"); nos sistemas antigos, a hierarquia do systemd
    let l = txt.lines().find(|l| l.contains(":name=systemd:")).or_else(|| txt.lines().find(|l| l.starts_with("0::")))?;
    let p = caminho(l)?;
    let partes: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
    let sem_fim = |s: &str| s.strip_suffix(".service").or_else(|| s.strip_suffix(".scope")).map(str::to_string);
    // a mais interna que seja uma unidade; um serviço pode ter subgrupos próprios
    let nome = partes.iter().rev().find_map(|s| sem_fim(s)).or_else(|| partes.last().map(|s| s.to_string()))?;
    Some(limpa(&unescape(&nome)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // linha no formato do /proc/PID/stat (52 campos)
    const KITTY: &str = "4242 (kitty) S 1 4242 4242 0 -1 4194560 81234 0 12 0 1500 320 0 0 20 0 27 0 \
                         98765 1234567890 45678 18446744073709551615 1 1 0 0 0 0 0 4096 17663 0 0 0 17 3 0 0 0 0 0 \
                         0 0 0 0 0 0 0 0";

    #[test]
    fn parse_stat_le_os_campos_usados() {
        let st = parse_stat(KITTY).unwrap();
        assert_eq!(
            st,
            Stat { comm: "kitty", state: b'S', ppid: 1, kthread: false, ticks: 1820, nice: 0, threads: 27, start: 98765, rss_pages: 45678 }
        );
    }

    #[test]
    fn parse_stat_aceita_nome_com_espaco_e_parenteses() {
        let linha = KITTY.replacen("(kitty)", "(Web Content (x))", 1);
        let st = parse_stat(&linha).unwrap();
        assert_eq!(st.comm, "Web Content (x)");
        assert_eq!(st.ticks, 1820);
        assert_eq!(st.start, 98765);
    }

    #[test]
    fn parse_stat_recusa_linha_sem_nome() {
        assert_eq!(parse_stat("4242 kitty S 1"), None);
        assert_eq!(parse_stat("4242 )kitty( S 1"), None);
    }

    #[test]
    fn thread_do_kernel_pela_flag_e_nao_pelo_pid_2() {
        let sleep = "2 (sleep) S 1 2 1 0 -1 4194304 100 0 0 0 0 0 0 0 20 0 1 0 50 1000 100 0";
        assert!(!parse_stat(sleep).unwrap().kthread);
        let kworker = "9 (kworker/0:0H) I 2 0 0 0 -1 69238880 0 0 0 0 0 3 0 0 0 -20 1 0 21 0 0 0";
        let st = parse_stat(kworker).unwrap();
        assert!(st.kthread);
        assert_eq!((st.ticks, st.nice, st.threads, st.start), (3, -20, 1, 21));
    }

    #[test]
    fn nome_cortado_no_meio_de_uma_letra_e_completado() {
        let cmd = "/usr/bin/zzva atualiza-ção\0--x\0";
        assert_eq!(complete_name("zzva atualiza-\u{FFFD}", cmd).as_deref(), Some("zzva atualiza-ção"));
        assert_eq!(
            complete_name("polkit-gnome-au", "/usr/lib/polkit-gnome-authentication-agent-1\0").as_deref(),
            Some("polkit-gnome-authentication-agent-1")
        );
        assert_eq!(complete_name("outro", cmd), None);
        assert_eq!(complete_name("\u{FFFD}", cmd), None);
    }

    #[test]
    fn processo_com_nome_invalido_aparece_na_lista() {
        // o nome vem do arquivo: 15 bytes que acabam no meio do 'ç'
        let dir = std::env::temp_dir().join(format!("aerotop-teste-nome-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("zzva atualiza-ção");
        std::fs::copy("/usr/bin/sleep", &exe).unwrap();
        // outro teste criando processo ao mesmo tempo pode segurar o arquivo
        // aberto para escrita por um instante (ETXTBSY)
        let mut filho = loop {
            match std::process::Command::new(&exe).arg("30").spawn() {
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => std::thread::sleep(std::time::Duration::from_millis(5)),
                r => break r.unwrap(),
            }
        };
        let pid = filho.id() as i32;
        let mut procs = Procs::new();
        procs.update(1 << 30);
        let nome = procs.list.iter().find(|p| p.pid == pid).map(|p| p.name.clone());
        filho.kill().unwrap();
        filho.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(nome.as_deref(), Some("zzva atualiza-ção"));
    }

    #[test]
    fn io_negado_ou_sem_base_fica_sem_valor() {
        let txt = "rchar: 9\nwchar: 9\nsyscr: 1\nsyscw: 1\nread_bytes: 4096\nwrite_bytes: 1000\ncancelled_write_bytes: 5\n";
        assert_eq!(parse_io(txt), Some(IoBytes { rd: 4096, wr: 1000 }));
        assert_eq!(parse_io(""), None);
        let mut io = Io::default();
        io.update(Some(IoBytes { rd: 0, wr: 0 }), None);
        assert_eq!(io.rate, None);
        io.update(Some(IoBytes { rd: 4096, wr: 1000 }), Some(2.0));
        assert_eq!(io.rate, Some((2048.0, 500.0)));
        io.update(None, Some(2.0));
        assert_eq!((io.rate, io.denied), (None, true));
    }

    #[test]
    fn linha_de_comando_sem_caracteres_de_controle() {
        assert_eq!(clean_cmdline("/bin/sh\0-c\0a\nb\x1b[2J\0\0").as_deref(), Some("/bin/sh -c a·b·[2J"));
        assert_eq!(clean_cmdline("\0"), None);
    }

    #[test]
    fn origem_pelo_cgroup() {
        let o = |s: &str| cgroup_origin(s);
        assert_eq!(o("0::/user.slice/user-1000.slice/session-2.scope\n").as_deref(), Some("session-2"));
        assert_eq!(o("0::/system.slice/NetworkManager.service\n").as_deref(), Some("NetworkManager"));
        assert_eq!(o("0::/user.slice/user@1000.service/app.slice/app-a\\x2db.service/sub\n").as_deref(), Some("app-a-b"));
        assert_eq!(o("5:cpu:/x\n1:name=systemd:/system.slice/sshd.service\n0::/\n").as_deref(), Some("sshd"));
        // threads do kernel ficam na raiz
        assert_eq!(o("0::/\n"), None);
    }

    #[test]
    fn detalhes_do_proprio_processo() {
        let mut procs = Procs::new();
        procs.update(1 << 30);
        let pid = std::process::id() as i32;
        let start = start_time(pid).unwrap();
        let d = procs.details(pid, start).unwrap();
        assert_eq!(d.exe.as_deref(), std::env::current_exe().unwrap().to_str());
        assert!(d.read_bytes.is_some() && d.swap.is_some() && d.cmdline.is_some());
        let agora = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        assert!((agora - d.started.unwrap()).abs() < 600);
        assert_eq!(procs.details(pid, start + 1), None);
    }

    #[test]
    fn status_em_bytes() {
        assert_eq!(status_kb("VmHWM:\t  2048 kB\nVmSwap:\t       3 kB\n", "VmSwap:"), Some(3072));
        assert_eq!(status_kb("Name:\tkthreadd\n", "VmSwap:"), None);
    }

    #[test]
    fn parse_uid_pega_o_uid_real() {
        let status = "Name:\tkitty\nState:\tS (sleeping)\nUid:\t1000\t1000\t1000\t1000\nGid:\t1000\n";
        assert_eq!(parse_uid(status), Some(1000));
        assert_eq!(parse_uid("Name:\tx\n"), None);
    }

    #[test]
    fn cpu_pct_em_porcento_de_um_nucleo() {
        assert_eq!(cpu_pct(100, 1.0, 100.0), 100.0);
        assert_eq!(cpu_pct(25, 2.0, 100.0), 12.5);
        assert_eq!(cpu_pct(25, 0.0, 100.0), 0.0);
    }

    #[test]
    fn is_same_reconhece_o_processo_pelo_inicio() {
        let mut filho = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = filho.id() as i32;
        let start = start_time(pid).unwrap();
        assert!(is_same(pid, start));
        // mesmo PID, outro nascimento = outro processo
        assert!(!is_same(pid, start + 1));
        filho.kill().unwrap();
        filho.wait().unwrap();
        assert!(!is_same(pid, start));
    }

    #[test]
    fn rank_segue_os_limites_da_legenda() {
        assert_eq!(Rank::of(50.0, 0.0, b'S'), Rank::Pesado);
        assert_eq!(Rank::of(0.0, 10.0, b'S'), Rank::Pesado);
        assert_eq!(Rank::of(0.5, 0.0, b'S'), Rank::Ativo);
        assert_eq!(Rank::of(0.0, 0.0, b'R'), Rank::Ativo);
        assert_eq!(Rank::of(0.4, 9.9, b'S'), Rank::SegundoPlano);
        assert!(Rank::Pesado < Rank::Ativo && Rank::Ativo < Rank::SegundoPlano);
    }
}
