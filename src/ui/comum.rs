//! O que as abas têm em comum: formatos de número, medidas do layout e os
//! blocos de resumo.
use crate::app::App;
use crate::ui::draw::{Cv, Item, R, bold, fg, hbar, meter, width};
use crate::ui::draw::{auto_scale, cut};
use crate::ui::theme::*;
use crate::util::{br, pyround};
use ratatui::style::Color;
use std::borrow::Cow;

/// Área de uma aba e o que cabe nela.
#[derive(Clone, Copy)]
pub struct Tela {
    pub r: R,
    /// altura para linhas em branco entre os painéis, eixo e todos os detalhes
    pub alto: bool,
    /// largura para as colunas completas
    pub largo: bool,
}

impl Tela {
    pub fn new(full: R) -> Tela {
        // tira 2 linhas de cima, 1 de baixo e 1 coluna de cada lado
        let r = R::new(full.x + 1, full.y + 2, full.w - 2, full.h - 3);
        Tela { r, alto: full.h >= 34, largo: full.w >= 100 }
    }

    /// Pequena demais para os painéis: só os blocos de resumo (ou a tabela).
    pub fn minima(&self) -> bool {
        self.r.w < 58 || self.r.h < 13
    }

    /// linhas em branco entre os painéis
    pub fn vao(&self) -> i32 {
        self.alto as i32
    }

    /// largura do medidor à esquerda do gráfico
    fn medidor(&self) -> i32 {
        if self.largo { 11 } else { 7 }
    }
}

/// Separa a área de um painel em medidor (à esquerda) e gráfico (o resto).
pub fn divide(t: &Tela, r: R) -> (R, R) {
    let m = t.medidor();
    (R::new(r.x, r.y, m, r.h), R::new(r.x + m + 2, r.y, r.w - m - 2, r.h))
}

/// Medidor grande: o número avisa pela cor, as barras não mudam.
pub fn medidor(cv: &mut Cv, r: R, v: Option<f64>, nome: &str, pal: &Pal) {
    meter(cv, r, v, nome, pal, nivel(v.unwrap_or(0.0), pal.lit));
}

// ───────────────────────── números ─────────────────────────
/// "23 %"
pub fn pct(v: f64) -> String {
    format!("{} %", pyround(v))
}

/// "4500 MB"
pub fn mb(v: u64) -> String {
    format!("{} MB", v >> 20)
}

/// Divisor e nome da unidade que deixa `v` com até 3 algarismos inteiros.
fn unidade(v: f64) -> (f64, &'static str) {
    const UN: [(f64, &str); 4] = [((1u64 << 40) as f64, "TB"), ((1u64 << 30) as f64, "GB"), ((1u64 << 20) as f64, "MB"), (1024.0, "KB")];
    // 1000 e não 1024: "1010 MB" ocuparia uma coluna a mais que "1,0 GB"
    UN.into_iter().find(|(d, _)| v >= d / 1024.0 * 1000.0).unwrap_or((1.0, "B"))
}

/// Uma casa decimal até 100 de MB para cima; nas unidades menores ela só distrai.
fn numero(v: f64, (div, un): (f64, &str)) -> String {
    let n = v / div;
    br(n, (n < 99.95 && !matches!(un, "B" | "KB")) as usize)
}

/// "10,4 GB", "457 GB", "36 KB"
pub fn tam(v: u64) -> String {
    let u = unidade(v as f64);
    format!("{} {}", numero(v as f64, u), u.1)
}

/// "10,4 de 108 GB": as duas na unidade do total.
pub fn de(usado: u64, total: u64) -> String {
    let u = unidade(total as f64);
    format!("{} de {} {}", numero(usado as f64, u), numero(total as f64, u), u.1)
}

/// "1,8 MB/s"
pub fn taxa(v: f64) -> String {
    let u = unidade(v);
    format!("{} {}/s", numero(v, u), u.1)
}

/// Tempo gasto: "12,4 s", "4 min 12 s", "1 h 3 min".
pub fn duracao(s: f64) -> String {
    let t = s as u64;
    match t {
        0..60 => format!("{} s", br((s * 10.0).floor() / 10.0, 1)),
        60..3600 => format!("{} min {} s", t / 60, t % 60),
        _ => format!("{} h {} min", t / 3600, t / 60 % 60),
    }
}

/// m°C → "46 °C"
pub fn graus(t: i64) -> String {
    format!("{} °C", pyround(t as f64 / 1000.0))
}

/// Item da grade de detalhes; sem dado aparece '--' apagado.
pub fn item(nome: &str, v: Option<String>) -> Item<'_> {
    match v {
        Some(v) => (nome, v, STRONG),
        None => (nome, "--".into(), DIM),
    }
}

/// A primeira opção que cabe em `w` colunas, da mais completa para a mais curta.
/// Se nenhuma couber, a última cortada.
pub fn cabe(w: i32, opcoes: &[String]) -> Cow<'_, str> {
    match opcoes.iter().find(|o| width(o) <= w) {
        Some(o) => Cow::Borrowed(o),
        None => cut(opcoes.last().map_or("", String::as_str), w),
    }
}

/// Colunas livres para o texto à direita do título de um painel.
pub fn sobra(r: R, titulo: &str) -> i32 {
    r.w - width(titulo) - 6
}

// ───────────────────────── blocos de resumo ─────────────────────────
/// Nome, valor e barra em duas linhas.
pub struct Bloco {
    nome: &'static str,
    valor: String,
    pct: Option<f64>,
    pal: &'static Pal,
    cor: Color,
}

impl Bloco {
    /// Bloco de porcentagem.
    pub fn pct(nome: &'static str, v: Option<f64>, pal: &'static Pal) -> Bloco {
        Bloco { nome, valor: v.map_or("--".into(), pct), pct: v, pal, cor: nivel(v.unwrap_or(0.0), WHITE) }
    }

    fn desenha(&self, cv: &mut Cv, r: R) {
        let larg = r.w.max(1) as f64;
        cv.fill_with(r, |x, y| grad(TILE, y as f64 * 0.75 + x as f64 / larg * 0.25));
        let vw = width(&self.valor).min(r.w - 2);
        cv.put_w(r.x + 1, r.y, r.w - 3 - vw, self.nome, fg(TEXT), false);
        cv.put_w(r.right() - 1 - vw, r.y, vw, &self.valor, bold(self.cor), true);
        if r.h > 1 {
            hbar(cv, r.x + 1, r.y + 1, r.w - 2, self.pct, self.pal.lit, self.pal.off);
        }
    }
}

/// Taxa de rede. A barra é o uso do link; se ele não é conhecido (Wi-Fi),
/// compara com `escala` (a redonda do último minuto).
pub fn bloco_taxa(app: &App, nome: &'static str, v: Option<f64>, escala: f64, pal: &'static Pal) -> Bloco {
    let uso = app.net.main().and_then(|n| n.util());
    let cor = nivel(uso.unwrap_or(0.0), WHITE);
    let pct = uso.or_else(|| Some((100.0 * v? / escala).min(100.0)));
    Bloco { nome, valor: v.map_or("--".into(), taxa), pct, pal, cor }
}

/// Os recursos lado a lado, para o alto da aba Processos.
pub fn resumo(app: &App) -> Vec<Bloco> {
    let mut v = vec![Bloco::pct("CPU", Some(app.cpu.total), &VERDE), Bloco::pct("Memória", Some(app.mem.percent), &VERDE)];
    if app.gpu.ok() {
        v.push(Bloco::pct("GPU", app.gpu_use, &VERDE));
    }
    v.push(Bloco::pct("Disco", app.disk.active(), &VERDE));
    let nic = app.net.main();
    let soma = nic.and_then(|n| Some(n.rx? + n.tx?));
    // a soma dos dois sentidos, na escala somada
    let escala = auto_scale(&app.hist.rx, 60) + auto_scale(&app.hist.tx, 60);
    v.push(bloco_taxa(app, "Rede", soma, escala, &VERDE));
    v
}

/// Blocos numa linha só, dividindo a largura toda.
pub fn blocos(cv: &mut Cv, r: R, itens: &[Bloco]) {
    let n = itens.len() as i32;
    for (i, b) in itens.iter().enumerate() {
        let i = i as i32;
        let (x0, x1) = (r.w * i / n, r.w * (i + 1) / n);
        b.desenha(cv, R::new(r.x + x0, r.y, x1 - x0 - (i < n - 1) as i32, r.h));
    }
}

/// Terminal pequeno demais para os painéis: só os blocos, em colunas.
pub fn so_blocos(cv: &mut Cv, r: R, itens: &[Bloco]) {
    let cols = ((r.w + 1) / 20).clamp(1, itens.len().max(1) as i32);
    let linhas = (itens.len() as i32 + cols - 1) / cols;
    let passo = if r.h >= linhas * 3 - 1 { 3 } else { 2 };
    let mut cv = cv.clipped(r);
    for (i, l) in itens.chunks(cols as usize).enumerate() {
        blocos(&mut cv, R::new(r.x, r.y + i as i32 * passo, r.w, 2), l);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeros_curtos_e_com_virgula() {
        const G: u64 = 1 << 30;
        assert_eq!(tam(0), "0 B");
        assert_eq!(tam(36 << 10), "36 KB");
        assert_eq!(tam(G * 115 / 2), "57,5 GB");
        assert_eq!(tam(1010 << 20), "1,0 GB");
        assert_eq!(de(G * 104 / 10, 108 * G), "10,4 de 108 GB");
        assert_eq!(de(G / 2, 2048 * G), "0,0 de 2,0 TB");
        assert_eq!(
            [0.0, 900.0, 340.0 * 1024.0, 1.8 * 1048576.0, 150.0 * 1048576.0].map(taxa),
            ["0 B/s", "900 B/s", "340 KB/s", "1,8 MB/s", "150 MB/s"]
        );
        assert_eq!([0.0, 12.49, 252.0, 3784.0].map(duracao), ["0,0 s", "12,4 s", "4 min 12 s", "1 h 3 min"]);
    }

    #[test]
    fn cabe_escolhe_a_mais_completa() {
        let o = ["Intel Xeon · 46 °C".to_string(), "46 °C".to_string()];
        assert_eq!((cabe(30, &o), cabe(10, &o), cabe(3, &o)), (o[0].as_str().into(), "46 °C".into(), "46…".into()));
    }
}
