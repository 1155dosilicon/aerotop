//! Aba 3: Processos.
use crate::app::{App, Col, nivel_nome};
use crate::collect::procs::{Proc, Rank, state_name};
use crate::ui::comum::*;
use crate::ui::draw::{Cv, Item, R, bold, cut, fg, grid, head, heat_cell, panel, width};
use crate::ui::theme::*;
use crate::util::{br, fmt_bytes, fmt_start};

/// Colunas da tabela.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum C {
    Nome,
    Pid,
    Usuario,
    Cpu,
    Mem,
    Disco,
    Gpu,
    Prioridade,
    Threads,
    Comando,
}

impl C {
    fn titulo(self) -> &'static str {
        match self {
            C::Nome => "Processo",
            C::Pid => "PID",
            C::Usuario => "Usuário",
            C::Cpu => "CPU",
            C::Mem => "Memória",
            C::Disco => "Disco",
            C::Gpu => "GPU",
            C::Prioridade => "Prioridade",
            C::Threads => "Threads",
            C::Comando => "Comando",
        }
    }

    fn a_direita(self) -> bool {
        matches!(self, C::Pid | C::Cpu | C::Mem | C::Disco | C::Gpu | C::Threads)
    }

    fn ordem(self) -> Option<Col> {
        Some(match self {
            C::Nome => Col::Nome,
            C::Pid => Col::Pid,
            C::Cpu => Col::Cpu,
            C::Mem => Col::Mem,
            C::Disco => Col::Disco,
            C::Gpu => Col::Gpu,
            _ => return None,
        })
    }
}

/// Vão entre as colunas.
const VAO: i32 = 2;

/// Colunas que cabem em `w` e a largura de cada uma; o nome fica com a sobra.
fn colunas(w: i32, gpu: bool) -> Vec<(C, i32)> {
    let (pid, usuario) = if w >= 98 { (8, 10) } else { (7, 9) };
    let mut v = vec![
        (C::Nome, 0),
        (C::Pid, pid),
        (C::Usuario, usuario),
        (C::Cpu, 8),
        (C::Mem, 10),
        (C::Disco, 10),
        (C::Gpu, 6),
        (C::Prioridade, 17),
        (C::Threads, 9),
        (C::Comando, 50),
    ];
    if !gpu {
        v.retain(|c| c.0 != C::Gpu);
    }
    let sobra = |v: &[(C, i32)]| w - v.iter().map(|c| c.1 + VAO).sum::<i32>();
    // tira uma coluna de cada vez, da menos importante, até o nome caber
    for (c, min) in
        [(C::Comando, 23), (C::Threads, 18), (C::Prioridade, 18), (C::Gpu, 18), (C::Usuario, 16), (C::Disco, 14), (C::Pid, 10), (C::Mem, 6)]
    {
        if sobra(&v) >= min {
            break;
        }
        v.retain(|x| x.0 != c);
    }
    let mut resta = sobra(&v).max(0);
    // tela muito larga: o comando corta mais que o nome
    if let Some(c) = v.iter_mut().find(|c| c.0 == C::Comando) {
        let mais = (resta - 40).max(0);
        c.1 += mais;
        resta -= mais;
    }
    v[0].1 = resta;
    v
}

pub fn desenha(cv: &mut Cv, app: &mut App, t: &Tela) {
    let r = t.r;
    app.compacto = !t.alto;
    let mut y = r.y;
    if !t.minima() {
        blocos(cv, R::new(r.x, y, r.w, 2), &resumo(app));
        y += 2 + t.vao();
    }
    let det = if t.alto && app.det_painel { if t.largo { 4 } else { 5 } } else { 0 };
    let th = r.bottom() - y - if det > 0 { det + 1 } else { 0 };
    tabela(cv, app, R::new(r.x, y, r.w, th));
    if det > 0 {
        detalhes(cv, app, R::new(r.x, r.bottom() - det, r.w, det), if t.largo { 4 } else { 3 });
    }
}

fn tabela(cv: &mut Cv, app: &mut App, t: R) {
    app.header_hits.clear();
    if t.h < 1 {
        app.set_table_rows(R::default());
        return;
    }
    let rows = R::new(t.x, t.y + 1, t.w, t.h - 1);
    app.set_table_rows(rows);
    // a última coluna é da barra de rolagem
    let cols = colunas(t.w - 1, app.gpu.ok());
    let mut cv = cv.clipped(t);
    cabecalho(&mut cv, app, t, &cols);

    let (vis, total) = (rows.h, app.view.len());
    let ram = app.mem.total;
    for k in 0..vis {
        let idx = app.scroll + k as usize;
        let y = rows.y + k;
        let sel = idx == app.cursor && idx < total;
        if sel {
            cv.grad_h(R::new(rows.x, y, rows.w, 1), SEL, 1.0);
        } else {
            cv.fill(R::new(rows.x, y, rows.w, 1), if idx % 2 == 1 { ROW_ALT } else { ROW });
        }
        let Some(&pi) = app.view.get(idx) else { continue };
        let pid = app.procs.list[pi].pid;
        let cmd = if cols.iter().any(|c| c.0 == C::Comando) { app.comando(pid).map(str::to_string) } else { None };
        let p = &app.procs.list[pi];
        let cor = match p.rank {
            Rank::Pesado => CRIT,
            Rank::Ativo => DOT_ON,
            Rank::SegundoPlano => DOT_OFF,
        };
        // na linha escolhida o cinza sumiria no azul
        cv.ch(rows.x, y, '●', fg(if sel && cor == DOT_OFF { TEXT } else { cor }));
        let mut x = rows.x + 2;
        for (c, w) in &cols {
            celula(&mut cv, app, p, &cmd, *c, R::new(x, y, *w, 1), sel, ram);
            x += w + VAO;
        }
    }
    if total == 0 && vis > 0 {
        let msg = if app.filter.trim().is_empty() {
            "Lendo os processos…".into()
        } else {
            format!("Nenhum processo com \"{}\"", app.filter.trim())
        };
        cv.put_c(rows.x, rows.y + vis.min(5) / 2, rows.w, &msg, fg(LABEL));
    }
    rolagem(&mut cv, rows, app.scroll, total);
}

fn cabecalho(cv: &mut Cv, app: &mut App, t: R, cols: &[(C, i32)]) {
    head(cv, t.x, t.y, t.w);
    let mut x = t.x + 2;
    // a busca ocupa o cabeçalho até antes da coluna da CPU
    let mut busca = 0;
    for (c, w) in cols {
        if *c == C::Cpu {
            busca = x - VAO - (t.x + 2);
        }
        let nome = match c.ordem() {
            Some(o) if o == app.ordem.col => format!("{} {}", c.titulo(), app.ordem.seta()),
            _ => c.titulo().to_string(),
        };
        // filtro ligado sem digitar: mostra qual é, para a lista curta não enganar
        if *c == C::Nome && app.filter_open && !app.filter_focus && !app.filter.is_empty() {
            cv.put_w(x, t.y, *w, &format!("Busca: {}", app.filter), bold(FOOT_KEY), false);
        } else {
            cv.put_w(x, t.y, *w, &nome, bold(WHITE), c.a_direita());
        }
        if let Some(o) = c.ordem() {
            app.header_hits.push((R::new(x, t.y, *w, 1), o));
        }
        x += w + VAO;
    }
    if !(app.filter_open && app.filter_focus) {
        return;
    }
    let area = R::new(t.x + 1, t.y, busca + 1, 1);
    cv.fill(area, FOOT_BG);
    app.header_hits.retain(|(r, _)| r.x >= area.right());
    let mut c = cv.clipped(area);
    let x = c.put(area.x + 1, t.y, "Buscar: ", bold(WHITE));
    // texto maior que o espaço: mostra o fim, que é onde se digita
    let cabe = area.right() - x - 1;
    let mut txt = app.filter.as_str();
    while width(txt) > cabe && !txt.is_empty() {
        txt = &txt[txt.chars().next().map_or(0, char::len_utf8)..];
    }
    let fim = c.put(x, t.y, txt, fg(STRONG));
    c.ch(fim, t.y, ' ', fg(BG).bg(STRONG));
    if app.filter.is_empty() {
        c.put(fim + 1, t.y, "nome do processo", fg(DIM));
    }
}

#[allow(clippy::too_many_arguments)] // desenho de uma célula: tudo aqui é da linha
fn celula(cv: &mut Cv, app: &App, p: &Proc, cmd: &Option<String>, c: C, r: R, sel: bool, ram: u64) {
    let porc = |v: f64| format!("{} %", br(v, 1));
    let dono = || p.uid.and_then(|u| app.procs.users.get(&u)).map_or("?".to_string(), String::clone);
    // `None` = sem permissão ou sem dado
    let v = match c {
        C::Nome => Some(p.name.clone()),
        C::Pid => Some(p.pid.to_string()),
        C::Usuario => Some(dono()),
        C::Cpu => Some(porc(p.cpu)),
        C::Mem => Some(fmt_bytes(p.rss as f64)),
        C::Disco => p.disk().map(taxa),
        C::Gpu => p.gpu.map(pct),
        C::Prioridade => Some(nivel_nome(p.nice).to_string()),
        C::Threads => Some(p.threads.to_string()),
        C::Comando => cmd.clone(),
    };
    let zero = match c {
        C::Cpu => p.cpu < 0.05,
        C::Mem => p.rss == 0,
        C::Disco => p.disk().is_none_or(|d| d < 1.0),
        C::Gpu => p.gpu.is_none_or(|g| g < 0.5),
        _ => v.is_none(),
    };
    // quanto a célula "esquenta" (0 a 1)
    let calor = match c {
        C::Cpu => p.cpu / 25.0,
        // 3% da RAM já é bastante para um processo só
        C::Mem => p.rss as f64 / (ram as f64 * 0.03).max(1.0),
        // a raiz separa 50 KB/s de 5 MB/s sem esconder nenhum dos dois
        C::Disco => p.disk().map_or(0.0, |d| (d / (20.0 * 1048576.0)).sqrt()),
        C::Gpu => p.gpu.map_or(0.0, |g| g / 25.0),
        _ => 0.0,
    };
    if !sel && !zero {
        heat_cell(cv, r.x, r.y, r.w, calor);
    }
    let cor = if sel {
        WHITE
    } else if zero {
        DIM
    } else if matches!(c, C::Nome | C::Pid | C::Usuario) && p.uid != Some(app.me) {
        OTHER_USER
    } else if c == C::Prioridade && p.nice != 0 && nivel_nome(p.nice) != "Normal" {
        if p.nice < 0 { WARN } else { OTHER_USER }
    } else if c == C::Comando {
        LABEL
    } else {
        TEXT
    };
    let st = if p.rank == Rank::Pesado && c == C::Nome || c == C::Cpu && p.cpu >= 50.0 {
        bold(if sel { WHITE } else { STRONG })
    } else {
        fg(cor)
    };
    cv.put_w(r.x, r.y, r.w, v.as_deref().unwrap_or("--"), st, c.a_direita());
}

fn rolagem(cv: &mut Cv, r: R, scroll: usize, total: usize) {
    let vis = r.h.max(0) as usize;
    if vis == 0 || total <= vis {
        return;
    }
    let polegar = (vis * vis / total).max(1);
    let pos = scroll * (vis - polegar) / (total - vis);
    for k in 0..vis {
        let on = k >= pos && k < pos + polegar;
        cv.ch(r.right() - 1, r.y + k as i32, '▐', fg(if on { ACCENT } else { SCROLL_TRACK }));
    }
}

// ───────────────────────── detalhes do processo escolhido ─────────────────────────
/// Título, texto à direita, linha de comando e campos do processo sob o cursor.
pub struct Ficha {
    pub nome: String,
    pub direita: String,
    pub comando: Option<String>,
    pub programa: Option<String>,
    pub itens: Vec<Item<'static>>,
}

pub fn ficha(app: &mut App) -> Option<Ficha> {
    let d = app.detalhes().cloned();
    let p = app.selecionado()?;
    let dono = p.uid.and_then(|u| app.procs.users.get(&u)).map_or("?", String::as_str);
    // SAFETY: time com ponteiro nulo só devolve a hora.
    let agora = unsafe { libc::time(std::ptr::null_mut()) } as i64;
    let estado = d.as_ref().map_or("encerrado", |d| state_name(d.state));
    let o = d.as_ref();
    let pai = o.filter(|d| d.ppid > 0).map(|d| match &d.parent {
        Some(n) => format!("{n} ({})", d.ppid),
        None => d.ppid.to_string(),
    });
    let itens = vec![
        item("Pai", pai),
        item("Swap", o.and_then(|d| d.swap).map(tam)),
        item("Início", o.and_then(|d| fmt_start(d.started?, agora))),
        item("Lido", o.and_then(|d| d.read_bytes).map(tam)),
        item("Tempo de CPU", o.map(|d| duracao(d.cpu_secs))),
        item("Gravado", o.and_then(|d| d.write_bytes).map(tam)),
        item("VRAM", p.vram.map(tam)),
        item("Origem", o.and_then(|d| d.origin.clone())),
        item("Pico de RAM", o.and_then(|d| d.rss_peak).map(tam)),
    ];
    Some(Ficha {
        nome: p.name.clone(),
        direita: format!("PID {} · {dono} · {estado}", p.pid),
        comando: o.and_then(|d| d.cmdline.clone()),
        programa: o.and_then(|d| d.exe.clone()),
        itens,
    })
}

/// Encurta o caminho do programa pelo meio, para os argumentos aparecerem:
/// "/home/eli/…/steamwebhelper --type=renderer".
fn encurta(cmd: &str, w: i32) -> String {
    let (prog, args) = cmd.split_at(cmd.find(' ').unwrap_or(cmd.len()));
    let Some((mut dir, base)) = prog.rsplit_once('/') else { return cut(cmd, w).into_owned() };
    let mut s = cmd.to_string();
    while width(&s) > w {
        match dir.rsplit_once('/') {
            Some((d, _)) if !d.is_empty() => dir = d,
            _ => break,
        }
        s = format!("{dir}/…/{base}{args}");
    }
    cut(&s, w).into_owned()
}

fn detalhes(cv: &mut Cv, app: &mut App, r: R, cols: i32) {
    let Some(f) = ficha(app) else {
        panel(cv, r, "Detalhes", "nenhum processo escolhido");
        return;
    };
    let nome = cut(&f.nome, r.w - width(&f.direita) - 8);
    let p = panel(cv, r, &nome, &f.direita);
    let mut cv = cv.clipped(p);
    let x = cv.put(p.x, p.y, "Comando ", fg(LABEL));
    match f.comando.or(f.programa) {
        Some(c) => cv.put(x, p.y, &encurta(&c, p.right() - x), fg(STRONG)),
        None => cv.put(x, p.y, "--", fg(DIM)),
    };
    // sobrando largura entra a quinta coluna, com o pico de RAM
    let cols = if p.w >= 150 { 5 } else { cols };
    grid(&mut cv, R::new(p.x, p.y + 1, p.w, p.h - 1), &f.itens, cols, p.h - 1);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nomes(w: i32, gpu: bool) -> Vec<C> {
        colunas(w, gpu).iter().map(|c| c.0).collect()
    }

    #[test]
    fn colunas_cabem_e_o_nome_sempre_aparece() {
        for w in 24..400 {
            let v = colunas(w, true);
            // o vão depois da última coluna é o que separa a tabela da rolagem
            assert!(v.iter().map(|c| c.1 + VAO).sum::<i32>() <= w, "{w}: {v:?}");
            assert_eq!(v[0].0, C::Nome);
            assert!(v[0].1 >= 6, "{w}: {v:?}");
            assert!(v.iter().any(|c| c.0 == C::Cpu));
        }
    }

    #[test]
    fn colunas_por_tamanho_de_tela() {
        use C::*;
        // 80, 120 e 190 colunas de terminal, menos as margens e a rolagem
        assert_eq!(nomes(77, true), [Nome, Pid, Usuario, Cpu, Mem, Disco]);
        assert_eq!(nomes(117, true), [Nome, Pid, Usuario, Cpu, Mem, Disco, Gpu, Prioridade, Threads]);
        assert_eq!(nomes(187, true).last(), Some(&Comando));
        assert!(!nomes(187, false).contains(&Gpu));
    }

    #[test]
    fn encurta_tira_pastas_do_meio() {
        let c = "/home/eli/.local/share/Steam/steamwebhelper --type=renderer";
        assert_eq!(encurta(c, 80), c);
        assert_eq!(encurta(c, 52), "/home/eli/.local/…/steamwebhelper --type=renderer");
        assert_eq!(encurta(c, 20), "/home/…/steamwebhel…");
        assert_eq!(encurta("sleep 1000", 6), "sleep…");
    }
}
