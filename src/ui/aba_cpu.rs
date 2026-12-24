//! Aba 1: CPU e Memória.
use crate::app::App;
use crate::ui::comum::*;
use crate::ui::draw::{Cv, Graph, Item, R, bold, fg, graph, grid, hbar, meter, panel, width};
use crate::ui::theme::*;
use crate::util::{br, fmt_uptime, pyround};
use ratatui::style::Color;

pub fn desenha(cv: &mut Cv, app: &App, t: &Tela) {
    let r = t.r;
    if t.minima() {
        let mut v = vec![Bloco::pct("CPU", Some(app.cpu.total), &VERDE), Bloco::pct("RAM", Some(app.mem.percent), &VERDE)];
        v.extend(app.zram.stats.as_ref().map(|z| Bloco::pct("Zram", Some(z.pct()), &AQUA)));
        return so_blocos(cv, r, &v);
    }
    let vao = t.vao();
    // na tela baixa a CPU fica com a parte maior: tem os medidores dos núcleos
    let hc = if t.alto { (r.h - vao + 1) / 2 } else { (r.h * 4 + 3) / 7 };
    cpu(cv, app, t, R::new(r.x, r.y, r.w, hc));
    let baixo = R::new(r.x, r.y + hc + vao, r.w, r.h - hc - vao);
    // na tela estreita o zram vira campos dentro do painel da memória
    let zw = if t.largo && app.zram.stats.is_some() { r.w * 36 / 100 } else { 0 };
    let mw = r.w - if zw > 0 { zw + 1 } else { 0 };
    memoria(cv, app, t, R::new(baixo.x, baixo.y, mw, baixo.h));
    if zw > 0 {
        zram(cv, app, t, R::new(baixo.x + mw + 1, baixo.y, zw, baixo.h));
    }
}

// ───────────────────────── CPU ─────────────────────────
/// Cor da temperatura (m°C): verde, laranja a 15 °C do limite, vermelho no limite.
fn cor_temp(t: i64, high: Option<i64>) -> Color {
    let high = high.unwrap_or(85_000);
    if t >= high {
        CRIT
    } else if t >= high - 15_000 {
        WARN
    } else {
        DOT_ON
    }
}

/// Tira do nome o que não ajuda a saber qual é o processador:
/// "Intel Xeon CPU E3-1270 V2 @ 3.50GHz" → "Intel Xeon E3-1270 V2".
fn nome_curto(nome: &str) -> String {
    let nome = nome.split(" @ ").next().unwrap_or(nome).replace(" CPU", "").replace(" Processor", "");
    let palavras = nome.split_whitespace().filter(|p| !p.ends_with("-Core"));
    palavras.collect::<Vec<_>>().join(" ")
}

fn cpu(cv: &mut Cv, app: &App, t: &Tela, r: R) {
    let nome = nome_curto(&app.cpu_name);
    let ghz = |k: u64| br(k as f64 / 1e6, 2);
    let temp = app.cpu_temp.pkg.map(graus);
    let agora = app.freq.avg.map(|f| format!("{} GHz", ghz(f)));
    let com_max = app.freq.avg.zip(app.freq.hw_max).filter(|(a, m)| a <= m).map(|(a, m)| format!("{} de {} GHz", ghz(a), ghz(m)));
    let junta = |v: [Option<String>; 3]| v.into_iter().flatten().collect::<Vec<_>>().join(" · ");
    let opcoes = [
        junta([Some(nome.clone()), com_max.or(agora.clone()), temp.clone()]),
        junta([Some(nome), agora.clone(), temp.clone()]),
        junta([agora, temp, None]),
    ];
    let p = panel(cv, r, "CPU", &cabe(sobra(r, "CPU"), &opcoes));
    let mut cv = cv.clipped(p);

    // grade de detalhes embaixo
    let cols = if p.w >= 110 { 4 } else { 3 };
    let itens = detalhes_cpu(app, t.alto, cols);
    let linhas = if t.alto { (itens.len() as i32 + cols - 1) / cols } else { 2 * (t.r.h >= 18) as i32 };
    let gh = p.h - linhas - t.vao();
    grid(&mut cv, R::new(p.x, p.bottom() - linhas, p.w, linhas), &itens, cols, linhas);

    let (m, g) = divide(t, R::new(p.x, p.y, p.w, gh));
    medidor(&mut cv, m, Some(app.cpu.total), "Total", &VERDE);
    let temps = app.cpu.ids.iter().any(|id| app.cpu_temp.of_cpu(*id).is_some());
    let (jeito, gw) = escolhe(app.cpu.per.len() as i32, g.w, gh, if t.r.w >= 158 { 7 } else { 5 }, temps);
    if gw > 0 {
        let hist = Graph { data: &app.hist.cpu, max: 100.0, pal: &VERDE, total: app.tiques, axis: true };
        graph(&mut cv, R::new(g.x, g.y, gw, gh), &hist);
    }
    let x = if gw > 0 { g.right() - jeito.largura() } else { g.x };
    nucleos(&mut cv, app, R::new(x, g.y, g.right() - x, gh), &jeito, temps);
}

fn detalhes_cpu(app: &App, alto: bool, cols: i32) -> Vec<Item<'static>> {
    let i = &app.cpu_info;
    let n = app.cpu.per.len().max(1) as f64;
    // carga igual ao número de CPUs = todas ocupadas; acima disso há fila
    let cor = |v: f64| nivel(100.0 * v / n, STRONG);
    let carga = |k: usize| app.load.avg.map(|a| a[k]);
    let item_carga = |nome, k| carga(k).map_or(item(nome, None), |v| (nome, br(v, 2), cor(v)));
    let nucleos = i.cores.zip(i.logical).map(|(c, l)| match i.sockets {
        Some(s) if s > 1 => format!("{c}/{l} em {s} CPUs"),
        _ => format!("{c} ({l} lógicos)"),
    });
    let virt = if i.in_vm { "é uma VM" } else { i.virt.unwrap_or("não") };
    let procs = item("Processos", app.counts.procs.map(|v| v.to_string()));
    let threads = item("Threads", (app.load.threads > 0).then(|| app.load.threads.to_string()));
    let pressao = item("Pressão CPU", app.psi.cpu.map(|p| format!("{} %", br(p.some, 1))));
    let nucleos = item("Núcleos", nucleos);
    let l3 = item("Cache L3", i.l3.map(|v| format!("{} MB", v >> 20)));
    let gov = item("Governador", app.freq.governor.clone());
    let ligado = item("Ligado", app.load.uptime.map(fmt_uptime));
    if !alto {
        let c = app.load.avg.map(|a| (format!("{} {}", br(a[0], 2), br(a[1], 2)), cor(a[0])));
        let carga = c.map_or(item("Carga", None), |(s, c)| ("Carga", s, c));
        let mut v = vec![procs, threads, carga, pressao, gov, ligado];
        if cols > 3 {
            v.extend([nucleos, l3]);
        }
        return v;
    }
    vec![
        procs,
        threads,
        item("Descritores", app.counts.fds.map(|v| v.to_string())),
        item_carga("Carga 1 min", 0),
        item_carga("5 min", 1),
        item_carga("15 min", 2),
        nucleos,
        l3,
        gov,
        pressao,
        item("Virtualização", Some(virt.to_string())),
        ligado,
    ]
}

/// Como mostrar cada CPU lógica, do mais bonito ao que cabe com muitas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Nucleos {
    /// medidores de barrinhas, em uma ou mais fileiras de `cols`
    Medidores { cols: i32, filas: i32, cw: i32 },
    /// número, barra deitada e %, uma CPU por linha
    Linhas { cols: i32, filas: i32, cw: i32 },
    /// só o número, sobre uma célula colorida
    Celulas { cols: i32, filas: i32 },
}

impl Nucleos {
    fn largura(&self) -> i32 {
        match *self {
            Nucleos::Medidores { cols, cw, .. } => cols * (cw + 1) - 1,
            Nucleos::Linhas { cols, cw, .. } => cols * (cw + 2) - 2,
            Nucleos::Celulas { cols, .. } => 4 + cols * 4 - 1,
        }
    }
}

/// Escolhe o jeito de mostrar `n` CPUs em `w` × `h` e a largura que sobra para o
/// gráfico (0 = sem gráfico). `cw` é a largura preferida de cada medidor.
fn escolhe(n: i32, w: i32, h: i32, cw: i32, temp: bool) -> (Nucleos, i32) {
    const GRAF_MIN: i32 = 16;
    let (n, h) = (n.max(1), h.max(1));
    let teto = |a: i32, b: i32| (a + b - 1) / b;
    let tenta = |lim: i32| {
        for filas in 1..=4.min(n) {
            // várias fileiras só com 3 barrinhas ou mais em cada medidor
            let barras = h / filas - 2 - temp as i32;
            if filas > 1 && barras < 3 {
                break;
            }
            for cw in [cw, 5] {
                let m = Nucleos::Medidores { cols: teto(n, filas), filas, cw };
                if m.largura() <= lim {
                    return Some(m);
                }
            }
        }
        let cols = teto(n, h);
        let linhas = (13..=20).rev().map(|cw| Nucleos::Linhas { cols, filas: teto(n, cols), cw });
        // a barra só cresce enquanto o gráfico continua com metade do espaço
        let l = linhas.into_iter().find(|l| l.largura() <= if matches!(l, Nucleos::Linhas { cw: 13, .. }) { lim } else { lim / 2 });
        if l.is_some() {
            return l;
        }
        // de 4 em 4 colunas fica mais fácil achar uma CPU
        let min = teto(n, h).max(8).min(n);
        [teto(min, 4) * 4, min].into_iter().map(|cols| Nucleos::Celulas { cols, filas: teto(n, cols) }).find(|c| c.largura() <= lim)
    };
    if let Some(m) = tenta(w - 2 - GRAF_MIN) {
        return (m, w - 2 - m.largura());
    }
    let corta = Nucleos::Celulas { cols: ((w - 3) / 4).max(1), filas: h };
    (tenta(w).unwrap_or(corta), 0)
}

fn nucleos(cv: &mut Cv, app: &App, r: R, jeito: &Nucleos, temps: bool) {
    let per = &app.cpu.per;
    let mut cv = cv.clipped(r);
    match *jeito {
        Nucleos::Medidores { cols, filas, cw } => {
            let alt = r.h / filas;
            // linha que sobrou vira espaço entre as fileiras
            let vao = if filas > 1 && r.h - alt * filas >= filas - 1 { 1 } else { 0 };
            // "CPU 10" não cabe em 5 colunas: aí fica só o número, em todos
            let completo = 4 + per.len().to_string().len() as i32 <= cw;
            for (i, v) in per.iter().enumerate() {
                let i = i as i32;
                let (x, y) = (r.x + i % cols * (cw + 1), r.y + i / cols * (alt + vao));
                let nome = if completo { format!("CPU {}", i + 1) } else { (i + 1).to_string() };
                let mh = alt - temps as i32;
                meter(&mut cv, R::new(x, y, cw, mh), Some(*v), &nome, &VERDE, nivel(*v, VERDE.lit));
                if temps {
                    let t = app.cpu.ids.get(i as usize).and_then(|id| app.cpu_temp.of_cpu(*id));
                    let (txt, cor) = t.map_or(("--".into(), DIM), |t| (graus(t), cor_temp(t, app.cpu_temp.high)));
                    cv.put_c(x, y + mh, cw, &txt, fg(cor));
                }
            }
        }
        Nucleos::Linhas { filas, cw, .. } => {
            for (i, v) in per.iter().enumerate() {
                let (c, l) = (i as i32 / filas, i as i32 % filas);
                let (x, y) = (r.x + c * (cw + 2), r.y + l);
                cv.put_w(x, y, 3, &(i + 1).to_string(), fg(LABEL), true);
                hbar(&mut cv, x + 4, y, cw - 10, Some(*v), VERDE.lit, VERDE.off);
                cv.put_w(x + cw - 5, y, 5, &pct(*v), bold(nivel(*v, VERDE.lit)), true);
            }
        }
        Nucleos::Celulas { cols, filas } => {
            let cabem = (cols * filas) as usize;
            for (i, v) in per.iter().enumerate().take(cabem) {
                let (c, l) = (i as i32 % cols, i as i32 / cols);
                let (x, y) = (r.x + 4 + c * 4, r.y + l);
                if c == 0 {
                    // número da primeira CPU da linha
                    cv.put_w(r.x, y, 3, &(i + 1).to_string(), fg(LABEL), true);
                }
                if i + 1 == cabem && per.len() > cabem {
                    cv.put_w(x, y, 3, &format!("+{}", per.len() - i), fg(LABEL), true);
                    break;
                }
                // aqui quem avisa é o fundo: laranja ou vermelho sobre verde não se lê
                let fundo = match nivel(*v, VERDE.lit) {
                    c if c == VERDE.lit => lerp(VERDE.off, c, v / 100.0 * 0.5),
                    c => lerp(BG, c, 0.65),
                };
                cv.fill(R::new(x, y, 3, 1), fundo);
                cv.put_w(x, y, 3, &pyround(*v).to_string(), bold(WHITE), true);
            }
            if filas < r.h {
                cv.put_w(r.x + 4, r.y + filas, r.w - 4, "uso de cada CPU, em %", fg(DIM), false);
            }
        }
    }
}

// ───────────────────────── memória ─────────────────────────
fn memoria(cv: &mut Cv, app: &App, t: &Tela, r: R) {
    let m = &app.mem;
    let uso = de(m.used, m.total);
    let mut opcoes = Vec::new();
    if let Some(k) = &app.ram.kind {
        if app.ram.count > 0 {
            opcoes.push(format!("{uso} · {k} · {} pente{}", app.ram.count, if app.ram.count > 1 { "s" } else { "" }));
        }
        opcoes.push(format!("{uso} · {k}"));
    }
    opcoes.extend(app.ram.hint.map(|h| format!("{uso} · {h}")));
    opcoes.push(uso);
    let p = panel(cv, r, "Memória", &cabe(sobra(r, "Memória"), &opcoes));
    let mut cv = cv.clipped(p);

    let linhas = if t.alto || t.r.h >= 18 { 2 } else { 0 };
    // alto: linha em branco, faixa, legenda, linha em branco e detalhes
    let baixo = if t.alto { 4 + linhas } else { 1 + linhas };
    let gh = p.h - baixo;
    let (me, g) = divide(t, R::new(p.x, p.y, p.w, gh));
    medidor(&mut cv, me, Some(m.percent), "RAM", &VERDE);
    graph(&mut cv, g, &Graph { data: &app.hist.mem, max: 100.0, pal: &VERDE, total: app.tiques, axis: t.alto });

    let y = p.y + gh + t.vao();
    faixa(&mut cv, app, R::new(p.x, y, p.w, 1), t.alto);
    // com o painel do zram ao lado, só sobra largura para duas colunas
    let cols = if p.w < 110 && t.largo && app.zram.stats.is_some() { 2 } else { 3 };
    grid(&mut cv, R::new(p.x, p.bottom() - linhas, p.w, linhas), &detalhes_mem(app, t), cols, linhas);
}

/// Faixa em uso / cache / livre, com a legenda embaixo se houver linha para ela.
fn faixa(cv: &mut Cv, app: &App, r: R, legenda: bool) {
    let m = &app.mem;
    let total = m.total.max(1) as f64;
    let col = |v: u64| pyround(v as f64 / total * r.w as f64) as i32;
    cv.fill(r, MEM_FREE);
    let usado = col(m.used);
    let cache = m.comp.reclaim.map(|c| col(m.used + c) - usado);
    cv.fill(R::new(r.x, r.y, usado, 1), MEM_USED);
    cv.fill(R::new(r.x + usado, r.y, cache.unwrap_or(0), 1), MEM_CACHE);
    if !legenda {
        return;
    }
    let mut x = r.x;
    for (i, (nome, v, cor, ini)) in
        [("Em uso", Some(m.used), MEM_USED, 0), ("Cache", m.comp.reclaim, MEM_CACHE, usado), ("Livre", m.comp.free, DIM, 0)]
            .into_iter()
            .enumerate()
    {
        let Some(v) = v else { continue };
        let txt = format!("{nome} {}", mb(v));
        // embaixo do próprio pedaço, sem passar por cima da anterior
        x = x.max(if i == 2 { r.right() - width(&txt) - 2 } else { r.x + ini });
        cv.put(x, r.y + 1, "■", fg(cor));
        x = cv.put(x + 2, r.y + 1, &txt, fg(TEXT)) + 2;
    }
}

fn compressao(z: &crate::collect::sys::ZramStats) -> String {
    // vazio, a divisão daria um número sem sentido
    if z.compr > 0 && z.orig > 1 << 20 { format!("{}x", br(z.orig as f64 / z.compr as f64, 1)) } else { "--".into() }
}

fn detalhes_mem(app: &App, t: &Tela) -> Vec<Item<'static>> {
    let (m, c) = (&app.mem, &app.mem.comp);
    let disp = item("Disponível", Some(mb(m.available)));
    let compart = item("Compartilhada", c.shared.map(mb));
    let conf = |nome| item(nome, c.committed.map(tam));
    let modif = item("Modificada", c.dirty.map(mb));
    let swap =
        item("Swap", Some(if m.swap_total > 0 { format!("{}/{} MB", m.swap_used >> 20, m.swap_total >> 20) } else { "não tem".into() }));
    let pressao = item("Pressão RAM", app.psi.mem.map(|p| format!("{} %", br(p.some, 1))));
    match app.zram.stats.as_ref() {
        Some(z) if !t.largo => vec![
            disp,
            item("Cache", c.reclaim.map(mb)),
            item("Zram", Some(format!("{}/{} MB", z.orig >> 20, z.size >> 20))),
            item("Ocupa na RAM", Some(mb(z.used))),
            conf("Confirm."),
            item("Compressão", Some(format!("{} {}", compressao(z), app.zram.alg))),
        ],
        _ if !t.largo => vec![disp, item("Cache", c.reclaim.map(mb)), swap, compart, conf("Confirm."), modif],
        _ => vec![disp, compart, conf("Confirmada"), modif, swap, pressao],
    }
}

fn zram(cv: &mut Cv, app: &App, t: &Tela, r: R) {
    let Some(z) = &app.zram.stats else { return };
    let p = panel(cv, r, "Zram", &pct(z.pct()));
    let mut cv = cv.clipped(p);
    let n = if t.alto {
        4
    } else if t.r.h >= 18 {
        3
    } else {
        1
    };
    let gh = p.h - if t.alto { 6 } else { n };
    let (m, g) = divide(t, R::new(p.x, p.y, p.w, gh));
    medidor(&mut cv, m, Some(z.pct()), "ZRAM", &AQUA);
    graph(&mut cv, g, &Graph { data: &app.hist.zram, max: 100.0, pal: &AQUA, total: app.tiques, axis: t.alto });
    let itens = [
        item("Guardado", Some(format!("{} de {} MB", z.orig >> 20, z.size >> 20))),
        item("Ocupa na RAM", Some(mb(z.used))),
        item("Compressão", Some(format!("{} ({})", compressao(z), app.zram.alg))),
        item("Economia", Some(mb(z.orig.saturating_sub(z.used)))),
    ];
    // uma coluna só: usa a largura toda, sem o vão entre colunas da grade
    for (i, it) in itens.iter().take(n as usize).enumerate() {
        crate::ui::draw::kv(&mut cv, p.x, p.bottom() - n + i as i32, p.w, it);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nome_curto_tira_o_que_sobra() {
        assert_eq!(nome_curto("Intel Xeon CPU E3-1270 V2 @ 3.50GHz"), "Intel Xeon E3-1270 V2");
        assert_eq!(nome_curto("AMD Ryzen 9 7950X 16-Core Processor"), "AMD Ryzen 9 7950X");
        assert_eq!(nome_curto("CPU desconhecida"), "CPU desconhecida");
    }

    #[test]
    fn todas_as_cpus_cabem_em_qualquer_largura() {
        // (largura ao lado do medidor, altura) em 80x24, 120x40 e 190x50
        for (w, h, cw) in [(65, 9, 5), (101, 13, 5), (171, 18, 7)] {
            for n in [1, 2, 4, 8, 16, 24, 32, 64, 128] {
                for temp in [false, true] {
                    let (j, gw) = escolhe(n, w, h, cw, temp);
                    let (cols, filas) = match j {
                        Nucleos::Medidores { cols, filas, .. } => {
                            assert!(filas == 1 || h / filas - 2 - temp as i32 >= 3);
                            (cols, filas)
                        }
                        Nucleos::Linhas { cols, filas, cw } => {
                            assert!(filas <= h && cw >= 13);
                            (cols, filas)
                        }
                        Nucleos::Celulas { cols, filas } => {
                            assert!(filas <= h);
                            (cols, filas)
                        }
                    };
                    assert!(cols * filas >= n, "{n} em {w}x{h}: {j:?}");
                    assert!(j.largura() + if gw > 0 { gw + 2 } else { 0 } <= w, "{n} em {w}x{h}: {j:?} {gw}");
                    // só 128 CPUs em 80x24 precisam do lugar do gráfico
                    assert!(gw >= 16 || (n, w) == (128, 65), "{n} em {w}x{h} perdeu o gráfico: {j:?}");
                }
            }
        }
        // o desenho de referência: 8 medidores de 5 colunas numa fileira
        assert_eq!(escolhe(8, 101, 13, 5, true), (Nucleos::Medidores { cols: 8, filas: 1, cw: 5 }, 52));
        assert_eq!(escolhe(8, 65, 9, 5, true).1, 16);
        assert_eq!(escolhe(16, 101, 13, 5, true).0, Nucleos::Medidores { cols: 8, filas: 2, cw: 5 });
    }
}
