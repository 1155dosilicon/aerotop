//! Ferramentas de desenho direto no Buffer do ratatui, sempre com recorte
//! (nada aqui pode dar panic com terminal pequeno), mais as peças da tela:
//! painel, medidor estilo Windows 7, gráfico de histórico, barra e grade.
use crate::ui::theme::*;
use crate::util::pyround;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};
use std::borrow::Cow;
use std::collections::VecDeque;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Copy, Default)]
pub struct R {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl R {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> R {
        R { x, y, w: w.max(0), h: h.max(0) }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn inter(&self, o: R) -> R {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        R::new(x, y, self.right().min(o.right()) - x, self.bottom().min(o.bottom()) - y)
    }
    pub fn shrink(&self, dx: i32, dy: i32) -> R {
        R::new(self.x + dx, self.y + dy, self.w - 2 * dx, self.h - 2 * dy)
    }
}

pub fn fg(c: Color) -> Style {
    Style::new().fg(c)
}
pub fn bold(c: Color) -> Style {
    Style::new().fg(c).add_modifier(Modifier::BOLD)
}

/// Colunas que o caractere ocupa: 2 nos japoneses, chineses e emojis, 0 nos
/// acentos soltos. Controle conta 1 porque é desenhado como '·'.
fn cwidth(c: char) -> i32 {
    c.width().map_or(1, |w| w as i32)
}

/// Largura na tela.
pub fn width(s: &str) -> i32 {
    s.chars().map(cwidth).sum()
}

/// Corta em `w` colunas, com '…' no fim se faltou espaço.
pub fn cut(s: &str, w: i32) -> Cow<'_, str> {
    if width(s) <= w {
        return Cow::Borrowed(s);
    }
    let mut out = String::new();
    let mut n = 0;
    for c in s.chars() {
        n += cwidth(c);
        if n >= w {
            break;
        }
        out.push(c);
    }
    if w > 0 {
        out.push('…');
    }
    Cow::Owned(out)
}

/// Caracteres invisíveis que mudam a direção do texto ou juntam células
/// vizinhas: num nome de processo só serviriam para bagunçar a linha.
fn invisivel(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

pub struct Cv<'a> {
    pub buf: &'a mut Buffer,
    pub clip: R,
}

impl Cv<'_> {
    pub fn clipped(&mut self, r: R) -> Cv<'_> {
        Cv { clip: self.clip.inter(r), buf: &mut *self.buf }
    }

    /// Se (x, y) é a segunda metade de um caractere largo, apaga a primeira:
    /// ela cobriria o que vai ser desenhado aqui.
    fn solta_par(&mut self, x: i32, y: i32) {
        if x > 0
            && let Some(cell) = self.buf.cell_mut((x as u16 - 1, y as u16))
            && cell.symbol().len() > 1
            && cell.symbol().width() > 1
        {
            cell.set_char(' ');
        }
    }

    /// Escreve um caractere numa célula. Os de controle viram '·': um nome de
    /// processo pode trazer uma sequência de escape, que o terminal executaria.
    pub fn ch(&mut self, x: i32, y: i32, c: char, st: Style) {
        if !self.clip.contains(x, y) {
            return;
        }
        self.solta_par(x, y);
        if let Some(cell) = self.buf.cell_mut((x as u16, y as u16)) {
            cell.set_char(if c.is_control() { '·' } else { c }).set_style(st);
        }
    }

    /// Escreve e devolve a coluna seguinte.
    pub fn put(&mut self, x: i32, y: i32, s: &str, st: Style) -> i32 {
        let mut cx = x;
        // célula do último caractere visível, onde entram os acentos soltos
        let mut ant: Option<i32> = None;
        for c in s.chars() {
            match cwidth(c) {
                0 => {
                    if !invisivel(c)
                        && let Some(cell) = ant.and_then(|px| self.buf.cell_mut((px as u16, y as u16)))
                    {
                        let w = cell.symbol().width();
                        let novo = format!("{}{c}", cell.symbol());
                        // se o acento mudasse a largura, o resto da linha sairia do
                        // lugar; e o limite evita uma pilha sem fim de acentos
                        if novo.width() == w && novo.len() <= 32 {
                            cell.set_symbol(&novo);
                        }
                    }
                }
                2 => {
                    if self.clip.contains(cx, y) && self.clip.contains(cx + 1, y) {
                        // a segunda metade primeiro: desenhá-la depois apagaria a outra
                        self.ch(cx + 1, y, ' ', st);
                        self.ch(cx, y, c, st);
                        ant = Some(cx);
                    } else {
                        // metade de um caractere não existe: deixa o espaço dele
                        self.ch(cx, y, ' ', st);
                        self.ch(cx + 1, y, ' ', st);
                        ant = None;
                    }
                    cx += 2;
                }
                _ => {
                    self.ch(cx, y, c, st);
                    ant = self.clip.contains(cx, y).then_some(cx);
                    cx += 1;
                }
            }
        }
        cx
    }

    /// Escreve dentro de uma largura fixa (corta o excesso; `right` alinha à direita).
    pub fn put_w(&mut self, x: i32, y: i32, w: i32, s: &str, st: Style, right: bool) {
        let s = cut(s, w);
        let off = if right { w - width(&s) } else { 0 };
        self.put(x + off, y, &s, st);
    }

    /// Escreve centralizado na largura `w` (corta o excesso).
    pub fn put_c(&mut self, x: i32, y: i32, w: i32, s: &str, st: Style) {
        let s = cut(s, w);
        let pad = (w - width(&s)).max(0);
        // com sobra ímpar, a mesma conta do `center` do Python
        self.put(x + pad / 2 + (pad & w & 1), y, &s, st);
    }

    pub fn fill(&mut self, r: R, bg: Color) {
        self.fill_with(r, |_, _| bg);
    }

    /// Limpa a área e pinta o fundo célula a célula; `f` recebe a coluna e a
    /// linha contadas a partir do canto de `r`, mesmo que ele esteja recortado.
    pub fn fill_with(&mut self, r: R, f: impl Fn(i32, i32) -> Color) {
        let v = self.clip.inter(r);
        for y in v.y..v.bottom() {
            if v.w > 0 {
                self.solta_par(v.x, y);
            }
            for x in v.x..v.right() {
                if let Some(cell) = self.buf.cell_mut((x as u16, y as u16)) {
                    // zera também negrito e sublinhado de quem estava embaixo
                    cell.reset();
                    cell.set_bg(f(x - r.x, y - r.y));
                }
            }
        }
    }

    /// Degradê da esquerda para a direita, que termina em `fim` (0 a 1) da largura.
    pub fn grad_h(&mut self, r: R, c: [Color; 2], fim: f64) {
        self.fill_with(r, |x, _| grad(c, x as f64 / (r.w as f64 * fim)));
    }

    /// Degradê de cima para baixo, que termina em `fim` (0 a 1) da altura.
    pub fn grad_v(&mut self, r: R, c: [Color; 2], fim: f64) {
        self.fill_with(r, |_, y| grad(c, y as f64 / ((r.h - 1).max(1) as f64 * fim)));
    }

    /// Borda arredondada.
    pub fn frame(&mut self, r: R, color: Color) {
        if r.w < 2 || r.h < 2 {
            return;
        }
        let st = fg(color);
        let (x1, y1) = (r.right() - 1, r.bottom() - 1);
        for x in r.x + 1..x1 {
            self.ch(x, r.y, '─', st);
            self.ch(x, y1, '─', st);
        }
        for y in r.y + 1..y1 {
            self.ch(r.x, y, '│', st);
            self.ch(x1, y, '│', st);
        }
        self.ch(r.x, r.y, '╭', st);
        self.ch(x1, r.y, '╮', st);
        self.ch(r.x, y1, '╰', st);
        self.ch(x1, y1, '╯', st);
    }
}

/// Faixa de cabeçalho: degradê com a marca clara na ponta esquerda.
pub fn head(cv: &mut Cv, x: i32, y: i32, w: i32) {
    let r = R::new(x, y, w, 1);
    cv.grad_h(r, HEAD, 0.8);
    cv.clipped(r).ch(x, y, '▌', fg(ACCENT));
}

/// Painel: cabeçalho com título, linha e texto à direita, e corpo em degradê.
/// Não tem borda: ela passaria no meio da célula e deixaria uma franja em volta.
/// Devolve a área útil (2 colunas de folga de cada lado).
pub fn panel(cv: &mut Cv, r: R, title: &str, right: &str) -> R {
    let body = R::new(r.x, r.y + 1, r.w, r.h - 1);
    if r.h > 0 {
        head(cv, r.x, r.y, r.w);
        let mut c = cv.clipped(R::new(r.x, r.y, r.w, 1));
        let title = cut(title, r.w - 4);
        let x0 = c.put(r.x + 2, r.y, &title, bold(WHITE)) + 1;
        // o título tem prioridade; o texto da direita encolhe, ou some se mal couber
        let right = cut(right, r.right() - 1 - x0);
        let x1 = if width(&right) > 1 { r.right() - 1 - width(&right) } else { r.right() + 1 };
        for x in x0..x1 - 1 {
            c.ch(x, r.y, '─', fg(LINE));
        }
        c.put(x1, r.y, if x1 > r.right() { "" } else { &right }, bold(STRONG));
        cv.grad_v(body, BODY, 0.625);
    }
    R::new(r.x + 2, body.y, r.w - 4, body.h)
}

/// Quantas de `n` partes acender: nenhuma só quando o número mostrado é 0, e
/// todas só perto de 100%.
fn acesas(v: f64, n: i32) -> i32 {
    let k = pyround(v.clamp(0.0, 100.0) / 100.0 * n as f64) as i32;
    if pyround(v) > 0 { k.max(1) } else { 0 }
}

/// Barra horizontal de uma linha. `None` (sem dado) fica toda apagada.
pub fn hbar(cv: &mut Cv, x: i32, y: i32, w: i32, value: Option<f64>, lit: Color, off: Color) {
    let v = value.unwrap_or(0.0);
    let on = acesas(v, w);
    // com uma célula só, quem mostra o valor é o brilho
    let lit = if w == 1 { lerp(off, lit, 0.25 + v / 100.0 * 0.75) } else { lit };
    for k in 0..w {
        cv.ch(x + k, y, '▄', fg(if k < on { lit } else { off }));
    }
}

/// Duas colunas de barrinhas (Gerenciador de Tarefas do Windows 7) ocupando
/// `r` inteiro; a porcentagem e o nome ficam por conta de quem chama.
/// Com uma linha só elas enchem para o lado: para cima, 1% e 100% seriam iguais.
pub fn bars(cv: &mut Cv, r: R, value: Option<f64>, lit: Color, off: Color) {
    if r.h == 1 {
        return hbar(cv, r.x, r.y, r.w, value, lit, off);
    }
    let on = acesas(value.unwrap_or(0.0), r.h);
    // menos de 3 colunas não comporta o vão do meio
    let vao = if r.w < 3 { -1 } else { (r.w - 1) / 2 };
    let w = if r.w < 3 { r.w } else { 2 * vao + 1 };
    for row in 0..r.h {
        let st = fg(if r.h - row <= on { lit } else { off });
        for k in (0..w).filter(|k| *k != vao) {
            cv.ch(r.x + k, r.y + row, '▄', st);
        }
    }
}

/// Medidor completo: barrinhas, porcentagem (na cor `num`) e nome embaixo.
/// Com pouca altura saem primeiro o nome e depois as barrinhas; o número fica.
pub fn meter(cv: &mut Cv, r: R, value: Option<f64>, name: &str, pal: &Pal, num: Color) {
    let mut cv = cv.clipped(r);
    let (tem_nome, tem_barras) = (r.h >= 3, r.h >= 2);
    let hb = r.h - 1 - tem_nome as i32;
    if tem_barras {
        bars(&mut cv, R::new(r.x, r.y, r.w, hb), value, pal.lit, pal.off);
    }
    // largura fixa: o número não dança quando passa de 9 para 10
    let casas = if r.w <= 7 { 3 } else { 2 };
    let txt = value.map_or("--".to_string(), |v| format!("{:>casas$} %", pyround(v)));
    cv.put_c(r.x, r.y + hb.max(0), r.w, &txt, if value.is_some() { bold(num) } else { fg(DIM) });
    if tem_nome {
        cv.put_c(r.x, r.bottom() - 1, r.w, name, fg(LABEL));
    }
}

/// Escala de um gráfico de velocidade: o menor número redondo (1, 2, 5, 10…
/// em B, KB, MB ou GB) que comporta as últimas `w` amostras.
pub fn auto_scale(data: &VecDeque<f64>, w: i32) -> f64 {
    // piso de 10 KB/s: sem ele, qualquer pacotinho perdido encheria o gráfico
    const PISO: f64 = 10.0 * 1024.0;
    let pico = data.iter().rev().take(w.max(0) as usize).copied().filter(|v| v.is_finite()).fold(0.0, f64::max);
    let mut un = 1024.0;
    while un < 1024f64.powi(5) {
        for m in [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0] {
            if m * un >= pico.max(PISO) {
                return m * un;
            }
        }
        un *= 1024.0;
    }
    pico
}

/// Texto da escala de [`auto_scale`]: "5 MB/s".
pub fn scale_label(v: f64) -> String {
    let (un, nome) = [(1024f64.powi(4), "TB"), (1024f64.powi(3), "GB"), (1024f64.powi(2), "MB"), (1024.0, "KB")]
        .into_iter()
        .find(|(u, _)| v >= *u)
        .unwrap_or((1.0, "B"));
    format!("{} {nome}/s", pyround(v / un))
}

/// O que o [`graph`] desenha.
pub struct Graph<'a> {
    /// uma amostra por segundo, a mais nova no fim
    pub data: &'a VecDeque<f64>,
    /// valor que enche a altura toda (100 para porcentagem)
    pub max: f64,
    pub pal: &'a Pal,
    /// segundos coletados até agora: a grade anda com os dados, como no Windows 7
    pub total: u64,
    /// usa a última linha para "52 s … agora"
    pub axis: bool,
}

/// Gráfico de histórico em área, com resolução de 1/8 de linha. Cada coluna é
/// 1 s e clareia perto do próprio topo, o que dá o brilho de vidro.
pub fn graph(cv: &mut Cv, r: R, g: &Graph) {
    const EIGHTHS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let axis = g.axis && r.h >= 2;
    let (w, h) = (r.w, if axis { r.h - 1 } else { r.h });
    if w <= 0 || h <= 0 {
        return;
    }
    cv.fill(R::new(r.x, r.y, w, h), g.pal.glass);
    let cor = |d: i32| fg(grad([g.pal.top, g.pal.base], d as f64 / 3.0));
    let brilho = [cor(0), cor(1), cor(2), cor(3)];
    let quarto = (h / 4).max(1);
    let n = g.data.len() as i32;
    for x in 0..w {
        // só as últimas `w` amostras, encostadas à direita
        let di = n - w + x;
        let v = if di >= 0 { g.data[di as usize] } else { 0.0 };
        let v = if g.max > 0.0 && v > 0.0 { (v / g.max).min(1.0) } else { 0.0 };
        let mut eighths = pyround(v * h as f64 * 8.0) as i32;
        if v > 0.0 {
            eighths = eighths.max(1); // pouco uso não pode parecer uso nenhum
        }
        let (full, part) = (eighths / 8, eighths % 8);
        let vert = (g.total as i64 - (w - x) as i64).rem_euclid(10) == 0;
        for row in 0..h {
            let idx = h - 1 - row; // 0 = linha de baixo
            let (c, st) = if idx < full {
                let d = full - 1 - idx + (part > 0) as i32;
                ('█', brilho[d.min(3) as usize])
            } else if idx == full && part > 0 {
                (EIGHTHS[part as usize], brilho[0])
            } else {
                let hor = h >= 8 && row > 0 && row % quarto == 0;
                let c = match (vert, hor) {
                    (true, true) => '┼',
                    (true, false) => '│',
                    (false, true) => '─',
                    (false, false) => continue,
                };
                (c, fg(g.pal.grid))
            };
            cv.ch(r.x + x, r.y + row, c, st);
        }
    }
    if axis {
        let mut c = cv.clipped(R::new(r.x, r.y + h, w, 1));
        let secs = format!("{w} s");
        if width(&secs) + 6 <= w {
            c.put(r.x, r.y + h, &secs, fg(DIM));
        }
        if w >= 5 {
            c.put(r.right() - 5, r.y + h, "agora", fg(DIM));
        }
    }
}

/// Item da [`grid`]: nome, valor e cor do valor.
pub type Item<'a> = (&'a str, String, Color);

/// Nome à esquerda e valor encostado à direita em `w` colunas. Se não couber,
/// o nome encolhe primeiro, até metade do espaço; o valor é o que interessa.
pub fn kv(cv: &mut Cv, x: i32, y: i32, w: i32, (label, value, color): &Item) {
    let vw = width(value).min(w - 1 - width(label).min(w / 2)).max(0);
    cv.put_w(x, y, w - vw - 1, label, fg(LABEL), false);
    cv.put_w(x + w - vw, y, vw, value, fg(*color), true);
}

/// Grade de detalhes, preenchida coluna por coluna; `r` é a área útil do
/// painel. O que passar de `cols` × `rows` (ou da altura de `r`) não aparece.
pub fn grid(cv: &mut Cv, r: R, items: &[Item], cols: i32, rows: i32) {
    if cols <= 0 || rows <= 0 {
        return;
    }
    // cada coluna deixa 3 de vão; a folga do painel à direita paga parte do último
    let cw = (r.w + 2) / cols;
    let mut cv = cv.clipped(r);
    for (i, it) in items.iter().take((cols * rows) as usize).enumerate() {
        let (c, row) = (i as i32 / rows, i as i32 % rows);
        kv(&mut cv, r.x + c * cw, r.y + row, cw - 3, it);
    }
}

/// Pinta o fundo de uma célula da tabela conforme a intensidade (0 a 1); chame
/// antes de escrever o valor. Sem uso, mantém a cor da linha.
pub fn heat_cell(cv: &mut Cv, x: i32, y: i32, w: i32, v: f64) {
    if let Some(c) = heat(v) {
        cv.fill(R::new(x, y, w, 1), c);
    }
}

/// Quebra de linha por palavras, mantendo os espaços duplos do texto.
pub fn wrap(s: &str, w: i32) -> Vec<String> {
    if width(s) <= w || w <= 0 {
        return vec![s.to_string()];
    }
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut rest = s;
    while !rest.is_empty() {
        // próximo pedaço = espaços + palavra
        let sp = rest.len() - rest.trim_start_matches(' ').len();
        let end = rest[sp..].find(' ').map_or(rest.len(), |i| sp + i);
        let (gap, word) = (&rest[..sp], &rest[sp..end]);
        rest = &rest[end..];
        if cur.is_empty() {
            cur.push_str(word);
        } else if width(&cur) + width(gap) + width(word) <= w {
            cur.push_str(gap);
            cur.push_str(word);
        } else if !word.is_empty() {
            lines.push(std::mem::replace(&mut cur, word.to_string()));
        }
    }
    lines.push(cur);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inter_recorta_e_nunca_fica_negativo() {
        let a = R::new(0, 0, 10, 5);
        let b = R::new(8, 3, 10, 10);
        let i = a.inter(b);
        assert_eq!((i.x, i.y, i.w, i.h), (8, 3, 2, 2));
        let longe = a.inter(R::new(50, 50, 3, 3));
        assert_eq!((longe.w, longe.h), (0, 0));
        assert!(!longe.contains(50, 50));
    }

    #[test]
    fn wrap_quebra_por_palavra() {
        assert_eq!(wrap("AMD Radeon RX 550  (Lexa PRO)", 12), ["AMD Radeon", "RX 550", "(Lexa PRO)"]);
        assert_eq!(wrap("curto", 20), ["curto"]);
        // palavra maior que a largura fica inteira (o desenho corta depois)
        assert_eq!(wrap("a palavragrande b", 5), ["a", "palavragrande", "b"]);
    }

    fn tela(w: u16, h: u16) -> Buffer {
        Buffer::empty(ratatui::layout::Rect::new(0, 0, w, h))
    }

    fn cv(buf: &mut Buffer) -> Cv<'_> {
        let clip = R::new(0, 0, buf.area.width as i32, buf.area.height as i32);
        Cv { buf, clip }
    }

    fn linha(b: &Buffer, y: u16) -> String {
        (0..b.area.width).map(|x| b[(x, y)].symbol()).collect()
    }

    /// células que não estão na cor apagada
    fn acesas_em(b: &Buffer, off: Color) -> usize {
        b.content.iter().filter(|c| c.symbol() == "▄" && c.fg != off).count()
    }

    #[test]
    fn controle_nunca_chega_ao_terminal() {
        let mut b = tela(20, 1);
        cv(&mut b).put(0, 0, "zz\x1b]2;P\x07\n\u{9b}x\u{7f}", Style::new());
        assert_eq!(linha(&b, 0).trim_end(), "zz·]2;P···x·");
        cv(&mut b).ch(0, 0, '\x1b', Style::new());
        assert_eq!(b[(0, 0)].symbol(), "·");
        assert_eq!(width("a\x1bb"), 3);
    }

    #[test]
    fn caractere_largo_ocupa_duas_colunas() {
        let mut b = tela(12, 1);
        let fim = cv(&mut b).put(0, 0, "zz日本語テ", Style::new());
        assert_eq!((fim, width("zz日本語テ")), (10, 10));
        assert_eq!(linha(&b, 0), "zz日 本 語 テ   ");
        // acento solto entra na célula da letra; os invisíveis somem
        let mut b = tela(6, 1);
        let fim = cv(&mut b).put(0, 0, "\u{301}ac\u{327}\u{202e}\u{200d}b", Style::new());
        assert_eq!((fim, b[(1, 0)].symbol(), b[(2, 0)].symbol()), (3, "c\u{327}", "b"));
        // o seletor de emoji alargaria a célula e tiraria o resto do lugar
        let mut b = tela(6, 1);
        cv(&mut b).put(0, 0, "❤\u{fe0f}b", Style::new());
        assert_eq!((b[(0, 0)].symbol(), b[(1, 0)].symbol()), ("❤", "b"));
    }

    #[test]
    fn caractere_largo_na_beirada_e_por_baixo() {
        let mut b = tela(5, 1);
        cv(&mut b).put(0, 0, "日本語", Style::new());
        assert_eq!(linha(&b, 0), "日 本  ");
        let mut b = tela(5, 1);
        cv(&mut b).put(-1, 0, "日ab", Style::new());
        assert_eq!(linha(&b, 0), " ab  ");
        // cobrir a segunda metade apaga a primeira
        let mut b = tela(4, 1);
        cv(&mut b).put(0, 0, "日本", Style::new());
        cv(&mut b).ch(1, 0, 'x', Style::new());
        assert_eq!(linha(&b, 0), " x本 ");
        cv(&mut b).put(0, 0, "日本", Style::new());
        cv(&mut b).fill(R::new(3, 0, 1, 1), Color::Black);
        assert_eq!(linha(&b, 0), "日   ");
    }

    #[test]
    fn cut_corta_pela_largura() {
        assert_eq!(cut("polkit-gnome", 8), "polkit-…");
        assert_eq!(cut("igual", 5), "igual");
        assert_eq!(cut("日本語", 4), "日…");
        assert_eq!((cut("abc", 1), cut("abc", 0), cut("abc", -2)), ("…".into(), "".into(), "".into()));
    }

    #[test]
    fn fill_apaga_o_negrito_de_baixo() {
        let mut b = tela(3, 1);
        cv(&mut b).put(0, 0, "abc", bold(WHITE));
        cv(&mut b).fill(R::new(0, 0, 3, 1), BG);
        cv(&mut b).put(0, 0, "x", fg(TEXT));
        assert_eq!((b[(0, 0)].modifier, b[(0, 0)].bg), (Modifier::empty(), BG));
    }

    #[test]
    fn painel_poe_titulo_linha_e_texto_a_direita() {
        let mut b = tela(30, 4);
        let util = panel(&mut cv(&mut b), R::new(1, 0, 28, 4), "CPU", "46 °C");
        assert_eq!(linha(&b, 0), " ▌ CPU ─────────────── 46 °C  ");
        assert_eq!((util.x, util.y, util.w, util.h), (3, 1, 24, 3));
        assert_eq!((b[(1, 0)].bg, b[(28, 0)].bg), (HEAD[0], HEAD[1]));
        assert_eq!((b[(1, 1)].bg, b[(1, 3)].bg, b[(0, 1)].bg), (BODY[0], BODY[1], Color::Reset));
        // sem texto à direita a linha vai até o fim; apertado, o título ganha
        let mut b = tela(12, 2);
        panel(&mut cv(&mut b), R::new(0, 0, 12, 2), "CPU", "");
        assert_eq!(linha(&b, 0), "▌ CPU ──────");
        panel(&mut cv(&mut b), R::new(0, 0, 12, 2), "Memória", "4,4 GB");
        assert_eq!(linha(&b, 0), "▌ Memória ──");
        panel(&mut cv(&mut b), R::new(0, 0, 12, 2), "CPU", "Intel Xeon");
        assert_eq!(linha(&b, 0), "▌ CPU Inte… ");
    }

    #[test]
    fn barras_nunca_iguais_em_1_e_100_por_cento() {
        for (w, h) in [(1, 1), (2, 1), (5, 1), (11, 1), (1, 2), (5, 2), (11, 2), (5, 9), (11, 15)] {
            let desenho = |v: Option<f64>| {
                let mut b = tela(w, h);
                bars(&mut cv(&mut b), R::new(0, 0, w as i32, h as i32), v, VERDE.lit, VERDE.off);
                b
            };
            let (zero, um, cem) = (desenho(Some(0.0)), desenho(Some(1.0)), desenho(Some(100.0)));
            assert_ne!(um, cem, "{w}x{h}");
            assert_ne!(um, zero, "{w}x{h}");
            assert_eq!(acesas_em(&zero, VERDE.off), 0);
            assert_eq!(acesas_em(&cem, VERDE.off), cem.content.iter().filter(|c| c.symbol() == "▄").count());
            assert_eq!(zero, desenho(None));
        }
    }

    #[test]
    fn medidor_com_e_sem_espaco() {
        let mut b = tela(5, 5);
        meter(&mut cv(&mut b), R::new(0, 0, 5, 5), Some(34.0), "CPU 1", &VERDE, VERDE.lit);
        assert_eq!([0, 2, 3, 4].map(|y| linha(&b, y)), ["▄▄ ▄▄", "▄▄ ▄▄", " 34 %", "CPU 1"]);
        assert_eq!((b[(0, 2)].fg, b[(0, 1)].fg), (VERDE.lit, VERDE.off));
        let mut b = tela(5, 2);
        meter(&mut cv(&mut b), R::new(0, 0, 5, 2), None, "CPU 1", &VERDE, VERDE.lit);
        assert_eq!([0, 1].map(|y| linha(&b, y)), ["▄▄▄▄▄", "  -- "]);
        let mut b = tela(5, 1);
        meter(&mut cv(&mut b), R::new(0, 0, 5, 1), Some(100.0), "CPU 1", &VERDE, CRIT);
        assert_eq!(linha(&b, 0), "100 %");
    }

    fn grafico(w: u16, h: u16, d: &[f64], max: f64, total: u64, axis: bool) -> Buffer {
        let mut b = tela(w, h);
        let data = d.iter().copied().collect();
        graph(&mut cv(&mut b), R::new(0, 0, w as i32, h as i32), &Graph { data: &data, max, pal: &VERDE, total, axis });
        b
    }

    #[test]
    fn grafico_clareia_perto_do_topo_e_tem_eixo() {
        let b = grafico(12, 6, &[100.0, 50.0, 0.1], 100.0, 0, true);
        assert_eq!(linha(&b, 5), "12 s   agora");
        let coluna = |x: u16| (0..5).map(|y| b[(x, y)].symbol()).collect::<String>();
        assert_eq!((coluna(9), coluna(10), coluna(11)), ("█████".into(), "  ▄██".into(), "    ▁".into()));
        let cores: Vec<_> = (0..5).map(|y| b[(9, y)].fg).collect();
        assert_eq!((cores[0], cores[3], cores[4]), (VERDE.top, VERDE.base, VERDE.base));
        assert_eq!(cores[1], lerp(VERDE.top, VERDE.base, 1.0 / 3.0));
        assert_eq!(b[(9, 0)].bg, VERDE.glass);
    }

    #[test]
    fn grade_do_grafico_anda_com_os_dados() {
        let vert = |total| {
            let b = grafico(25, 8, &[], 100.0, total, false);
            assert_eq!(b[(0, 2)].symbol(), if linha(&b, 2).starts_with('┼') { "┼" } else { "─" });
            linha(&b, 1).chars().enumerate().filter(|(_, c)| *c == '│').map(|(i, _)| i).collect::<Vec<_>>()
        };
        assert_eq!(vert(100), [5, 15]);
        assert_eq!(vert(101), [4, 14, 24]);
        assert_eq!(vert(110), vert(100));
        // no começo do programa o contador é menor que a largura
        assert_eq!(vert(0), [5, 15]);
    }

    #[test]
    fn grafico_aguenta_valor_estranho() {
        let b = grafico(4, 2, &[f64::NAN, f64::INFINITY, -5.0, 900.0], 100.0, 3, false);
        assert_eq!((b[(0, 1)].symbol(), b[(1, 0)].symbol(), b[(2, 1)].symbol(), b[(3, 0)].symbol()), (" ", "█", " ", "█"));
        grafico(4, 2, &[1.0], 0.0, 3, true);
    }

    #[test]
    fn escala_automatica_usa_numero_redondo() {
        let d = |v: &[f64]| v.iter().copied().collect::<VecDeque<_>>();
        let mb = 1024.0 * 1024.0;
        let txt = |v: &[f64], w| scale_label(auto_scale(&d(v), w));
        assert_eq!(txt(&[], 10), "10 KB/s");
        assert_eq!(txt(&[3.2 * mb, 1.0], 10), "5 MB/s");
        // o pico já saiu da parte visível
        assert_eq!(txt(&[3.2 * mb, 1.0], 1), "10 KB/s");
        assert_eq!(txt(&[501.0 * 1024.0], 10), "1 MB/s");
        assert_eq!(txt(&[500.0 * 1024.0], 10), "500 KB/s");
        assert_eq!(txt(&[900.0 * mb, f64::NAN], 10), "1 GB/s");
    }

    #[test]
    fn grade_de_detalhes_enche_por_coluna() {
        let mut b = tela(30, 2);
        let it = |l, v: &str| (l, v.to_string(), STRONG);
        let itens = [it("Clock", "300 MHz"), it("Rede", "casa"), it("PCIe", "x8"), it("Total recebido", "8,9 GB"), it("fora", "x")];
        grid(&mut cv(&mut b), R::new(0, 0, 30, 2), &itens, 2, 2);
        assert_eq!(linha(&b, 0), "Clock 300 MHz   PCIe       x8 ");
        assert_eq!(linha(&b, 1), "Rede     casa   Total… 8,9 GB ");
    }

    #[test]
    fn celula_quente_so_com_uso() {
        let mut b = tela(3, 1);
        heat_cell(&mut cv(&mut b), 0, 0, 1, 0.0);
        heat_cell(&mut cv(&mut b), 1, 0, 2, 1.0);
        assert_eq!([0, 1, 2].map(|x| b[(x, 0)].bg), [Color::Reset, HEAT[1], HEAT[1]]);
    }

    #[test]
    fn nenhum_tamanho_ou_posicao_quebra() {
        let data = VecDeque::from(vec![50.0; 40]);
        for w in -1..14 {
            for h in -1..10 {
                for (x, y) in [(0, 0), (-3, -2), (8, 2), (100, 100)] {
                    let mut b = tela(10, 4);
                    let mut c = cv(&mut b);
                    let r = R { x, y, w, h }; // sem o new(), que tira os negativos
                    panel(&mut c, r, "Memória 日本", "4,4 de 15,5 GB");
                    bars(&mut c, r, Some(50.0), VERDE.lit, VERDE.off);
                    meter(&mut c, r, Some(75.0), "CPU 1", &AQUA, WARN);
                    graph(&mut c, r, &Graph { data: &data, max: 100.0, pal: &AQUA, total: 7, axis: true });
                    grid(&mut c, r, &[("Clock 日", "1 日 MHz".into(), TEXT)], 3, 2);
                    hbar(&mut c, x, y, w, Some(1.0), AQUA.lit, AQUA.off);
                    heat_cell(&mut c, x, y, w, 0.5);
                    c.put_c(x, y, w, "olá mundo", Style::new());
                    c.put_w(x, y, w, "olá mundo", Style::new(), true);
                    c.grad_h(r, SEL, 1.0);
                    c.frame(r, ACCENT);
                }
            }
        }
    }
}
