//! Todas as cores do visual "Vidro" (Windows 7: verde aceso sobre vidro azul).
use ratatui::style::Color;
use std::sync::LazyLock;

pub const fn rgb(h: u32) -> Color {
    Color::Rgb((h >> 16) as u8, (h >> 8) as u8, h as u8)
}

/// fundo da página, também usado para pintar a margem do terminal (OSC 11)
pub const BG_HEX: u32 = 0x060d18;
pub const BG: Color = rgb(BG_HEX);
pub const FOOT_BG: Color = rgb(0x0f2a40);
pub const FOOT_KEY: Color = rgb(0xffc24a);

// textos
pub const TEXT: Color = rgb(0xd3e4f2);
pub const STRONG: Color = rgb(0xe8f6ff);
pub const WHITE: Color = rgb(0xffffff);
pub const LABEL: Color = rgb(0x86abc8);
pub const DIM: Color = rgb(0x5d84a4);

// degradês: [começo, fim]
pub const TABS: [Color; 2] = [rgb(0x2a7fb4), rgb(0x123a58)];
/// linha de baixo da barra de abas ('▀' sobre o fundo da página)
pub const TABS_EDGE: [Color; 2] = [rgb(0x1b5f8c), rgb(0x0d2c44)];
/// cabeçalho dos painéis; termina em 80% da largura
pub const HEAD: [Color; 2] = [rgb(0x2a86bd), rgb(0x12324d)];
/// corpo dos painéis, de cima para baixo; termina perto de 60% da altura
pub const BODY: [Color; 2] = [rgb(0x14304a), rgb(0x0a1728)];
/// blocos de resumo da aba Processos (o fim é o mesmo do corpo dos painéis)
pub const TILE: [Color; 2] = [rgb(0x1d4f73), BODY[1]];
/// linha selecionada da tabela
pub const SEL: [Color; 2] = [rgb(0x2a86bd), rgb(0x1b5f8c)];
/// intensidade das células da tabela, de pouco a muito uso
pub const HEAT: [Color; 2] = [rgb(0x10314a), rgb(0x2a86bd)];

pub const TAB_OFF: Color = rgb(0xd5ecfb);
pub const TAB_ON: Color = rgb(0x03263d);
pub const TAB_ON_BG: Color = rgb(0x5fbdee);
pub const ACCENT: Color = rgb(0x5ec8ff);
pub const LINE: Color = rgb(0x2f6288);

/// Cores de um medidor e do gráfico que fica ao lado dele.
#[derive(Clone, Copy, Debug)]
pub struct Pal {
    pub lit: Color,
    pub off: Color,
    /// gráfico: topo da coluna
    pub top: Color,
    /// gráfico: base da coluna
    pub base: Color,
    pub grid: Color,
    /// fundo do gráfico
    pub glass: Color,
}

/// CPU, RAM, GPU, atividade do disco e recebimento.
pub const VERDE: Pal =
    Pal { lit: rgb(0x2bff2b), off: rgb(0x0c3a12), top: rgb(0x5dff6a), base: rgb(0x127a2a), grid: rgb(0x0d3320), glass: rgb(0x04100c) };
/// Zram, VRAM, espaço em disco e envio.
pub const AQUA: Pal =
    Pal { lit: rgb(0x5ec8ff), off: rgb(0x0b2b3d), top: rgb(0x9fe0ff), base: rgb(0x1f5f88), grid: rgb(0x123248), glass: rgb(0x04101c) };

// faixa da memória
pub const MEM_USED: Color = VERDE.lit;
pub const MEM_CACHE: Color = rgb(0x1c7d96);
pub const MEM_FREE: Color = rgb(0x163247);

// tabela
pub const ROW: Color = rgb(0x0d1b2c);
pub const ROW_ALT: Color = rgb(0x0a1524);
pub const OTHER_USER: Color = rgb(0x8492a2);
pub const SCROLL_TRACK: Color = rgb(0x173a55);
pub const DOT_ON: Color = rgb(0x3ddc54);
pub const DOT_OFF: Color = rgb(0x53616f);

/// a partir de 70%
pub const WARN: Color = rgb(0xffb347);
/// a partir de 90%
pub const CRIT: Color = rgb(0xff5a4d);

// diálogo e busca
pub const DIALOG_BG: Color = rgb(0x16202f);
pub const BTN_ERR: Color = rgb(0xba3c5b);
pub const BTN_ERR_OFF: Color = rgb(0x4a2531);
pub const BTN_PRI: Color = rgb(0x0178d4);
pub const BTN_PRI_OFF: Color = rgb(0x1c3550);

/// Cor do número ao lado de um medidor: as barras continuam verdes, só ele avisa.
pub fn nivel(pct: f64, normal: Color) -> Color {
    if pct >= 90.0 {
        CRIT
    } else if pct >= 70.0 {
        WARN
    } else {
        normal
    }
}

/// O terminal mostra cores de 24 bits? Sem elas um degradê vira listras.
fn tem_truecolor(env: impl Fn(&str) -> Option<String>) -> bool {
    let term = env("TERM").unwrap_or_default();
    env("COLORTERM").is_some_and(|c| c == "truecolor" || c == "24bit")
        || term.ends_with("-direct")
        || ["kitty", "alacritty", "foot", "ghostty", "wezterm"].iter().any(|t| term.contains(t))
}

// nos testes é sempre sim, para não depender do terminal de quem roda
static TRUECOLOR: LazyLock<bool> = LazyLock::new(|| cfg!(test) || tem_truecolor(|k| std::env::var(k).ok()));

/// Mistura de `a` (t = 0) até `b` (t = 1).
pub fn lerp(a: Color, b: Color, t: f64) -> Color {
    let (Color::Rgb(r0, g0, b0), Color::Rgb(r1, g1, b1)) = (a, b) else { return a };
    let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
    let m = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t).round() as u8;
    Color::Rgb(m(r0, r1), m(g0, g1), m(b0, b1))
}

/// [`lerp`] para enfeite: sem cor de 24 bits fica só a primeira cor.
pub fn grad(c: [Color; 2], t: f64) -> Color {
    if *TRUECOLOR { lerp(c[0], c[1], t) } else { c[0] }
}

/// Fundo de uma célula da tabela pela intensidade (0 a 1); `None` = sem destaque.
pub fn heat(v: f64) -> Option<Color> {
    (v > 0.0).then(|| lerp(HEAT[0], HEAT[1], v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lerp_nas_pontas_no_meio_e_fora() {
        let (a, b) = (rgb(0x000000), rgb(0x64c8ff));
        assert_eq!(lerp(a, b, 0.0), a);
        assert_eq!(lerp(a, b, 1.0), b);
        assert_eq!(lerp(a, b, 0.5), rgb(0x326480));
        assert_eq!((lerp(a, b, -3.0), lerp(a, b, 9.0), lerp(a, b, f64::NAN)), (a, b, a));
        // cor sem RGB não tem meio-termo
        assert_eq!(lerp(Color::Red, b, 0.5), Color::Red);
    }

    #[test]
    fn heat_so_pinta_o_que_tem_uso() {
        assert_eq!((heat(0.0), heat(-1.0), heat(f64::NAN)), (None, None, None));
        assert_eq!(heat(7.0), Some(HEAT[1]));
        assert_ne!(heat(0.1), heat(0.9));
    }

    #[test]
    fn nivel_muda_em_70_e_90() {
        assert_eq!([0.0, 69.9, 70.0, 89.9, 90.0].map(|p| nivel(p, WHITE)), [WHITE, WHITE, WARN, WARN, CRIT]);
    }

    #[test]
    fn truecolor_pelas_variaveis_do_terminal() {
        let env = |v: &'static [(&str, &str)]| move |k: &str| v.iter().find(|(n, _)| *n == k).map(|(_, x)| x.to_string());
        assert!(tem_truecolor(env(&[("TERM", "tmux-256color"), ("COLORTERM", "truecolor")])));
        assert!(tem_truecolor(env(&[("TERM", "xterm-kitty")])));
        assert!(!tem_truecolor(env(&[("TERM", "linux")])));
        assert!(!tem_truecolor(env(&[])));
    }
}
