//! Desenho da tela: barra de abas, a aba aberta, rodapé e o que fica por cima.
use crate::app::{App, Tab};
use crate::ui::comum::{Tela, pct};
use crate::ui::draw::{Cv, R, bold, fg, width};
use crate::ui::theme::*;
use crate::ui::{aba_cpu, aba_disco, aba_gpu, aba_proc, janelas};
use crate::util::fmt_uptime;
use ratatui::Frame;
use ratatui::buffer::Buffer;

pub fn draw(f: &mut Frame, app: &mut App) {
    pinta(f.buffer_mut(), app);
}

fn pinta(buf: &mut Buffer, app: &mut App) {
    let a = buf.area;
    let full = R::new(a.x as i32, a.y as i32, a.width as i32, a.height as i32);
    let mut cv = Cv { buf, clip: full };
    cv.fill(full, BG);
    if full.w < 4 || full.h < 4 {
        return;
    }
    barra(&mut cv, app, full);
    rodape(&mut cv, app, R::new(full.x, full.bottom() - 1, full.w, 1));
    let t = Tela::new(full);
    {
        let mut cv = cv.clipped(t.r);
        match app.tab {
            Tab::Cpu => aba_cpu::desenha(&mut cv, app, &t),
            Tab::Gpu => aba_gpu::desenha(&mut cv, app, &t),
            Tab::Proc => aba_proc::desenha(&mut cv, app, &t),
            Tab::Disco => aba_disco::desenha(&mut cv, app, &t),
        }
        if app.tab == Tab::Proc && app.det_janela && app.compacto {
            janelas::detalhes(&mut cv, app, t.r);
        }
    }
    if app.ajuda {
        // cobre também a linha de baixo da barra de abas, se precisar
        janelas::ajuda(&mut cv, R::new(full.x, full.y + 1, full.w, full.h - 2));
    }
    janelas::avisos(&mut cv, app, R::new(full.x, full.y, full.w, full.h - 1));
    janelas::dialogo(&mut cv, app, full);
}

// ───────────────────────── barra de abas ─────────────────────────
const ABAS: [(&str, &str, Tab); 4] = [
    ("1 CPU e Memória", "1 CPU", Tab::Cpu),
    ("2 GPU", "2 GPU", Tab::Gpu),
    ("3 Processos", "3 Proc.", Tab::Proc),
    ("4 Disco e Rede", "4 Disco", Tab::Disco),
];

fn barra(cv: &mut Cv, app: &mut App, full: R) {
    cv.grad_h(R::new(full.x, full.y, full.w, 1), TABS, 1.0);
    for x in 0..full.w {
        cv.ch(full.x + x, full.y + 1, '▀', fg(grad(TABS_EDGE, x as f64 / full.w as f64)));
    }
    app.tab_hits.clear();
    let mut x = full.x + 1;
    let soma: i32 = ABAS.iter().map(|a| width(a.0) + 3).sum();
    for (longo, curto, tab) in ABAS {
        // na tela estreita, o nome curto; mais ainda, só o número
        let nome = if soma < full.w {
            longo
        } else if full.w >= 36 {
            curto
        } else {
            &curto[..1]
        };
        let w = width(nome) + 2;
        let on = app.tab == tab;
        if on {
            cv.fill(R::new(x, full.y, w, 1), TAB_ON_BG);
            for k in 0..w {
                cv.ch(x + k, full.y + 1, '▀', fg(ACCENT));
            }
        }
        cv.put(x + 1, full.y, nome, if on { bold(TAB_ON) } else { fg(TAB_OFF) });
        app.tab_hits.push((R::new(x, full.y, w, 2), tab));
        x += w + 1;
    }
    if full.w < 100 {
        return;
    }
    let porc = |nome: &str, v: Option<f64>| (format!("{nome} {}", v.map_or("--".into(), pct)), nivel(v.unwrap_or(0.0), STRONG));
    let mut itens = vec![porc("CPU", Some(app.cpu.total)), porc("RAM", Some(app.mem.percent))];
    if app.gpu.ok() {
        itens.push(porc("GPU", app.gpu_use));
    }
    itens.extend(app.load.uptime.map(|u| (format!("ligado {}", fmt_uptime(u)), STRONG)));
    // sem espaço para tudo, o tempo ligado é o primeiro a sair
    while itens.iter().map(|i| width(&i.0) + 3).sum::<i32>() > full.right() - x {
        itens.pop();
    }
    let mut fim = full.right() - 1;
    for (txt, cor) in itens.iter().rev() {
        fim -= width(txt);
        cv.put(fim, full.y, txt, fg(*cor));
        fim -= 3;
    }
}

// ───────────────────────── rodapé ─────────────────────────
/// (tecla, o que faz, importância): só as que valem agora, na ordem da tela.
fn teclas(app: &App) -> Vec<(&'static str, &'static str, u8)> {
    const SAIR: u8 = 9;
    if app.dialog.is_some() {
        return vec![("← →", "Escolher", 1), ("Enter", "Confirmar", 3), ("Esc", "Cancelar", 2), ("Ctrl+Q", "Sair", SAIR)];
    }
    if app.ajuda {
        return vec![("q", "Sair", SAIR), ("Esc", "Fechar a ajuda", 1)];
    }
    if app.tab != Tab::Proc {
        return vec![("q", "Sair", SAIR), ("1-4", "Abas", 1), ("?", "Ajuda", 2)];
    }
    if app.filter_open && app.filter_focus {
        return vec![("Enter", "Manter filtro", 2), ("Esc", "Limpar busca", 3), ("↑ ↓", "Escolher", 1), ("Ctrl+Q", "Sair", SAIR)];
    }
    let mut v = vec![("/", "Buscar", 7)];
    if app.filter_open {
        v.push(("Esc", "Limpar busca", 6));
    }
    v.extend([
        ("k", "Encerrar", 6),
        ("o", "Ordenar", 5),
        ("+/-", "Prioridade", 4),
        ("t", "Kernel", 3),
        ("Enter", "Detalhes", 2),
        ("1-4", "Abas", 1),
        ("?", "Ajuda", 5),
        ("q", "Sair", SAIR),
    ]);
    v
}

/// Tira as menos importantes até caber em `w`; a de sair fica sempre.
fn que_cabem(mut v: Vec<(&'static str, &'static str, u8)>, w: i32) -> Vec<(&'static str, &'static str, u8)> {
    while v.len() > 1 && v.iter().map(|(k, d, _)| width(k) + width(d) + 3).sum::<i32>() - 2 > w {
        let menor = v.iter().map(|t| t.2).min();
        // no empate sai a que está mais à direita
        let i = v.iter().rposition(|t| Some(t.2) == menor).unwrap_or(0);
        v.remove(i);
    }
    v
}

fn rodape(cv: &mut Cv, app: &App, r: R) {
    cv.fill(r, FOOT_BG);
    let mut x = r.x + 1;
    for (tecla, faz, _) in que_cabem(teclas(app), r.w - 2) {
        x = cv.put(x, r.y, tecla, bold(FOOT_KEY));
        x = cv.put(x + 1, r.y, faz, fg(TEXT)) + 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};

    const TODAS: [Tab; 4] = [Tab::Cpu, Tab::Gpu, Tab::Proc, Tab::Disco];

    fn tela(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app)).unwrap();
        let b = t.backend().buffer();
        (0..h).map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect()).collect()
    }

    fn com_cpus(app: &mut App, n: usize) {
        // valores diferentes, para conferir que todos aparecem
        app.cpu.per = (0..n).map(|i| (i * 7 % 101) as f64).collect();
        app.cpu.ids = (0..n).collect();
    }

    fn tecla(app: &mut App, c: KeyCode) -> bool {
        app.on_key(KeyEvent::new(c, KeyModifiers::NONE))
    }

    #[test]
    fn nenhum_tamanho_quebra_e_sair_sempre_aparece() {
        let mut app = App::new();
        for tab in TODAS {
            app.set_tab(tab);
            for w in [1, 4, 5, 9, 20, 35, 36, 57, 59, 60, 61, 79, 80, 99, 100, 119, 120, 159, 160, 190, 320] {
                for h in [1, 3, 4, 5, 8, 12, 15, 16, 17, 20, 21, 23, 24, 33, 34, 40, 50, 100] {
                    let l = tela(&mut app, w, h);
                    if w >= 9 && h >= 4 {
                        assert!(l.last().unwrap().contains("q Sair"), "{w}x{h}: {:?}", l.last());
                    }
                }
            }
        }
    }

    /// PC inventado com `n` CPUs e valores nos extremos: discos e adaptadores de
    /// sobra, nomes largos, gráficos com falhas e leituras que não deram certo.
    fn pc_falso(n: usize) -> App {
        use crate::collect::{disk, gpu, net, procs, sys};
        const T: u64 = 1 << 40;
        let mut a = App::new();
        com_cpus(&mut a, n);
        a.cpu.total = 100.0;
        a.cpu_name = "AMD Ryzen Threadripper PRO 7995WX 96-Core Processor @ 2.50GHz 日本語".repeat(2);
        a.mem = sys::Mem::default();
        if n > 1 {
            (a.mem.total, a.mem.used, a.mem.available, a.mem.percent) = (12 * T, 11 * T, T, 91.7);
            (a.mem.comp.free, a.mem.comp.reclaim, a.mem.comp.committed) = (Some(0), Some(T), Some(u64::MAX));
            a.zram.stats = Some(sys::ZramStats { size: T, orig: 2 * T, compr: 1, used: 3 * T });
        }
        let sens = gpu::Sensors { vram_used: Some(i64::MAX), vram_total: Some(1), gtt_used: Some(-1), ..Default::default() };
        a.gpu = if n == 8 { gpu::Gpu::sem_placa() } else { gpu::Gpu::falsa(sens) };
        a.gpu_use = (n != 8).then_some(f64::NAN);
        let cheio = Some(disk::Space { total: 0, used: T, avail: 0 });
        a.disk.list =
            (0..n % 40).map(|i| disk::DiskDev::falso(&format!("nvme{i}n1"), &[("/mnt/日本語/jogos", cheio), ("/", None)])).collect();
        for (i, d) in a.disk.list.iter_mut().enumerate() {
            (d.active, d.read, d.ops, d.resp_ms) = (Some(i as f64 * 9.0), Some(1e15), Some(1e9), Some(1e9));
        }
        a.disk.rate = (n > 1).then_some((1e9, 1e15, 0.0));
        let mut nics = vec![net::Nic::falso("wlp0s26u1u1u1u1", net::NicKind::Wifi), net::Nic::falso("eth0", net::NicKind::Cabo)];
        (nics[1].rx, nics[1].tx, nics[1].speed) = (Some(1e15), Some(0.0), Some(1));
        nics.rotate_left(n % 2);
        a.net = net::Net::falsa(if n == 8 { vec![] } else { nics });
        for h in [&mut a.hist.cpu, &mut a.hist.mem, &mut a.hist.zram, &mut a.hist.gpu, &mut a.hist.vram, &mut a.hist.disco, &mut a.hist.rx]
        {
            *h = (0..n * 9 % 600).map(|i| [f64::NAN, 0.0, 1e15, 55.0, f64::INFINITY, -1.0][i % 6]).collect();
        }
        a.set_tab(Tab::Proc);
        let nome = ["日本語テキスト", "a\x1b[2J\u{301}", "", "polkit-gnome-authentication-agent-1"];
        let um = |i: usize| procs::Proc {
            pid: i32::MAX - i as i32,
            start: 0,
            name: nome[i % 4].into(),
            cpu: 12_800.0 / (i + 1) as f64,
            rss: u64::MAX,
            nice: -20,
            threads: u32::MAX,
            uid: Some(u32::MAX),
            rank: procs::Rank::Pesado,
            kthread: false,
            disk_rd: Some(1e15),
            disk_wr: Some(1e15),
            gpu: Some(100.0),
            vram: Some(u64::MAX),
        };
        a.procs.list = (0..n * 3 - 3).map(um).collect();
        a.view = (0..a.procs.list.len()).collect();
        a
    }

    /// Desenha as quatro abas em tamanhos de 1x1 a 250x70, um a cada `passo`,
    /// revezando o que pode estar aberto por cima.
    fn varre(passo: usize) {
        // SAFETY: getpid nunca falha.
        let eu = unsafe { libc::getpid() };
        std::thread::scope(|s| {
            for n in [1, 2, 8, 24, 64, 256] {
                s.spawn(move || {
                    let mut app = pc_falso(n);
                    for (i, (w, h)) in
                        (1..=250u16).flat_map(|w| (1..=70u16).map(move |h| (w, h))).enumerate().skip(n % passo).step_by(passo)
                    {
                        app.toasts.clear();
                        if i % 5 == 0 {
                            app.notify("aviso 日本語 ".repeat(i % 9), crate::app::Sev::Warn);
                        }
                        app.dialog = (i % 7 == 0).then(|| crate::app::Dialog::falso(eu, "日本語 nome comprido de processo", i % 2 == 0));
                        app.ajuda = i % 11 == 0;
                        app.det_janela = i % 3 == 0;
                        (app.filter_open, app.filter_focus) = (i % 4 == 0, i % 8 == 0);
                        app.filter = "日本 busca".repeat(i % 5);
                        // no fim da lista e no começo
                        app.cursor = if i % 2 == 0 { app.view.len().saturating_sub(1) } else { 0 };
                        for tab in TODAS {
                            app.tab = tab;
                            let mut b = Buffer::empty(ratatui::layout::Rect::new(0, 0, w, h));
                            pinta(&mut b, &mut app);
                            let ult = |y: u16| unicode_width::UnicodeWidthStr::width(b[(w - 1, y)].symbol());
                            assert!((0..h).all(|y| ult(y) <= 1), "{n} CPUs em {w}x{h}: metade de um caractere na beirada");
                            assert!(!b.content.iter().any(|c| c.symbol().contains(char::is_control)), "{n} CPUs em {w}x{h}: controle");
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn varredura_de_tamanhos_abas_e_nucleos() {
        varre(61);
    }

    /// `CARGO_PROFILE_TEST_OPT_LEVEL=2 cargo test -- --ignored`: todos os tamanhos.
    #[test]
    #[ignore = "demora cerca de um minuto"]
    fn varredura_completa() {
        varre(1);
    }

    #[test]
    fn todas_as_cpus_aparecem() {
        let mut app = App::new();
        for n in [1, 16, 32, 64, 128] {
            com_cpus(&mut app, n);
            for (w, h) in [(80, 24), (120, 40), (190, 50)] {
                let txt = tela(&mut app, w, h)[3..].join(" ").replace(['▄', '█', '─', '│', '┼'], " ");
                // tira cada valor uma vez: se faltar um, alguma CPU sumiu
                let mut achados: Vec<&str> = txt.split_whitespace().collect();
                for v in &app.cpu.per {
                    let i = achados.iter().position(|a| *a == v.to_string());
                    assert!(i.is_some(), "{n} CPUs em {w}x{h}: falta {v}");
                    achados.swap_remove(i.unwrap());
                }
            }
        }
    }

    #[test]
    fn sem_gpu_e_sem_zram() {
        let mut app = App::new();
        app.gpu = crate::collect::gpu::Gpu::sem_placa();
        app.gpu_use = None;
        app.zram.stats = None;
        let l = tela(&mut app, 120, 40);
        assert!(!l[0].contains("GPU 0") && !l[0].contains("GPU --") && l[0].contains("RAM "), "{}", l[0]);
        assert!(!l.join("").contains("Zram") && !l.join("").contains("ZRAM"));
        // a memória ocupa a largura toda
        assert_eq!(l[21].matches('▌').count(), 1);
        app.set_tab(Tab::Gpu);
        assert!(tela(&mut app, 80, 24).join("").contains("não encontrada"));
        app.set_tab(Tab::Proc);
        assert!(!tela(&mut app, 120, 40)[2].contains("GPU"));
    }

    #[test]
    fn rodape_so_tem_teclas_da_aba() {
        let mut app = App::new();
        let pe = |app: &mut App, w| tela(app, w, 24).pop().unwrap().trim().to_string();
        assert_eq!(pe(&mut app, 80), "q Sair  1-4 Abas  ? Ajuda");
        app.set_tab(Tab::Proc);
        assert_eq!(pe(&mut app, 80), "/ Buscar  k Encerrar  o Ordenar  +/- Prioridade  t Kernel  ? Ajuda  q Sair");
        assert!(pe(&mut app, 120).contains("Enter Detalhes"));
        tecla(&mut app, KeyCode::Char('/'));
        assert!(!pe(&mut app, 80).contains("Encerrar"));
        assert!(pe(&mut app, 80).ends_with("Ctrl+Q Sair"));
    }

    #[test]
    fn ajuda_abre_fecha_e_cabe_em_80x24() {
        let mut app = App::new();
        assert!(!tecla(&mut app, KeyCode::Char('?')));
        let l = tela(&mut app, 80, 24);
        let txt = l.join("\n");
        assert!(txt.contains("Ajuda") && txt.contains("Em qualquer aba") && txt.contains("sem dado ou sem permissão"), "{txt}");
        assert!(!l.iter().any(|l| l.contains('…')), "texto cortado:\n{txt}");
        // a tecla que fecha não faz mais nada
        assert!(!tecla(&mut app, KeyCode::Char('3')));
        assert!(app.tab == Tab::Cpu && !app.ajuda);
        tecla(&mut app, KeyCode::Char('?'));
        assert!(tecla(&mut app, KeyCode::Char('q')));
    }

    #[test]
    fn enter_mostra_os_detalhes_conforme_o_tamanho() {
        let mut app = App::new();
        app.set_tab(Tab::Proc);
        let tem = |app: &mut App, w, h| tela(app, w, h).iter().any(|l| l.contains("Tempo de CPU"));
        assert!(tem(&mut app, 120, 40));
        tecla(&mut app, KeyCode::Enter);
        assert!(!tem(&mut app, 120, 40));
        // tela baixa: janela, fechada até pedir
        assert!(!tem(&mut app, 80, 24));
        tecla(&mut app, KeyCode::Enter);
        assert!(tem(&mut app, 80, 24));
        tecla(&mut app, KeyCode::Esc);
        assert!(!tem(&mut app, 80, 24));
    }

    #[test]
    fn busca_no_cabecalho_nao_gasta_linha() {
        let mut app = App::new();
        app.set_tab(Tab::Proc);
        let antes = tela(&mut app, 80, 24);
        assert!(antes[4].contains("Processo") && antes[4].contains("CPU ▼"), "{}", antes[4]);
        for c in ['/', 'z', 'q', '~'] {
            tecla(&mut app, KeyCode::Char(c));
        }
        let l = tela(&mut app, 80, 24);
        assert!(l[4].contains("Buscar: zq~") && l[4].contains("CPU ▼"), "{}", l[4]);
        assert!(l.iter().any(|l| l.contains("Nenhum processo com \"zq~\"")));
        tecla(&mut app, KeyCode::Enter);
        assert!(tela(&mut app, 80, 24)[4].contains("Busca: zq~"));
    }
}
