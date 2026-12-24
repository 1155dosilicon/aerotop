//! Aba 2: GPU.
use crate::app::App;
use crate::ui::comum::*;
use crate::ui::draw::{Cv, Graph, R, bold, fg, graph, grid, panel, wrap};
use crate::ui::theme::*;
use crate::util::{br, pyround};

pub fn desenha(cv: &mut Cv, app: &App, t: &Tela) {
    let r = t.r;
    if !app.gpu.ok() {
        return sem_gpu(cv, app, r);
    }
    let s = &app.gpu.sens;
    if t.minima() {
        return so_blocos(cv, r, &[Bloco::pct("GPU", app.gpu_use, &VERDE), Bloco::pct("VRAM", s.vram_pct(), &AQUA)]);
    }
    let vao = t.vao();
    let cols = if t.largo { 4 } else { 3 };
    let linhas = if t.r.h < 16 {
        0
    } else if t.alto && !t.largo {
        4
    } else {
        3
    };
    let det = if linhas > 0 { linhas + 1 } else { 0 };
    let resto = r.h - det - vao * if det > 0 { 2 } else { 1 };
    let h1 = (resto * 3 + 2) / 5;

    // uso
    let temp = s.temp.map(|t| format!(" · {}", graus(t))).unwrap_or_default();
    // sem ler os processos dos outros, o número é só uma parte do uso
    let parte = if app.gpu.only_mine() { " · só os seus processos" } else { "" };
    let nome = app.gpu.name.replace("  (", " (");
    let curto = nome.split(" (").next().unwrap_or("");
    let rg = R::new(r.x, r.y, r.w, h1);
    let opcoes = [format!("{nome}{parte}{temp}"), format!("{curto}{parte}{temp}"), format!("{curto}{temp}"), format!("AMD Radeon{temp}")];
    let p = panel(cv, rg, "GPU", &cabe(sobra(rg, "GPU"), &opcoes));
    let (m, g) = divide(t, p);
    medidor(cv, m, app.gpu_use, "GPU", &VERDE);
    graph(cv, g, &Graph { data: &app.hist.gpu, max: 100.0, pal: &VERDE, total: app.tiques, axis: true });

    // memória
    let mib = |v: i64| pyround(v as f64 / (1u64 << 20) as f64);
    let vram = s.vram_used.zip(s.vram_total).map_or("--".into(), |(u, t)| format!("{} de {} MB", mib(u), mib(t)));
    let p = panel(cv, R::new(r.x, r.y + h1 + vao, r.w, resto - h1), "Memória de vídeo", &vram);
    let (m, g) = divide(t, p);
    medidor(cv, m, s.vram_pct(), "VRAM", &AQUA);
    graph(cv, g, &Graph { data: &app.hist.vram, max: 100.0, pal: &AQUA, total: app.tiques, axis: t.alto });
    if det == 0 {
        return;
    }

    // detalhes
    let driver = app.gpu.pdev().map_or("amdgpu".into(), |p| format!("amdgpu · {p}"));
    let p = panel(cv, R::new(r.x, r.bottom() - det, r.w, det), "Detalhes", &driver);
    let mhz = |v: Option<i64>| v.filter(|v| *v > 0).map(|v| format!("{} MHz", v / 1_000_000));
    let consumo = s.power.map(|p| {
        let w = br(p as f64 / 1e6, 1);
        s.cap.filter(|c| *c > 0).map_or(format!("{w} W"), |c| format!("{w} de {} W", pyround(c as f64 / 1e6)))
    });
    let gtt = s.gtt_used.map(|u| match s.gtt_total.filter(|_| p.w >= 110) {
        Some(tot) => format!("{} de {} MB", mib(u), mib(tot)),
        None => format!("{} MB", mib(u)),
    });
    let pcie = s.pcie_speed.as_ref().map(|v| s.pcie_width.map_or(v.clone(), |w| format!("{v} x{w}")));
    let monitor = if s.outputs.is_empty() { "nenhum".into() } else { s.outputs.join(", ") };
    // "113-D0912600-100": apertado, fica só o código do meio
    let vbios = app.gpu.vbios.as_deref().map(|v| match v.split('-').nth(1) {
        Some(meio) if t.largo && p.w < 110 => meio.to_string(),
        _ => v.to_string(),
    });
    let itens = [
        item("Clock GPU", mhz(s.sclk)),
        item("Clock VRAM", mhz(s.mclk)),
        item("Tensão", s.volt.map(|v| format!("{} V", br(v as f64 / 1000.0, 3)))),
        item("Consumo", consumo),
        item("Ventoinha", s.fan.map(|f| format!("{f} RPM"))),
        item("Memória GTT", gtt),
        item("PCIe", pcie),
        item("Decodificação", app.gpu.dec.map(pct)),
        item("Codificação", app.gpu.enc.map(pct)),
        item("Monitor", Some(monitor)),
        item("Desempenho", s.level.clone()),
        item("vBIOS", vbios),
    ];
    grid(cv, p, &itens, cols, linhas);
}

/// Sem placa AMD: explica em vez de mostrar medidores vazios.
fn sem_gpu(cv: &mut Cv, app: &App, r: R) {
    let p = panel(cv, r, "GPU", "");
    let mut cv = cv.clipped(p);
    let porque =
        "Esta aba lê os dados do driver amdgpu, das placas AMD. Com Nvidia ou Intel ela fica vazia; as outras abas funcionam igual.";
    let texto = wrap(porque, p.w.min(64));
    let y = p.y + ((p.h - texto.len() as i32 - 2) / 2).max(0);
    cv.put_c(p.x, y, p.w, &app.gpu.name, bold(WHITE));
    for (i, l) in texto.iter().enumerate() {
        cv.put_c(p.x, y + 2 + i as i32, p.w, l, fg(LABEL));
    }
}
