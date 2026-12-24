//! O que aparece por cima das abas: pergunta de encerrar, detalhes do processo,
//! ajuda e avisos.
use crate::app::{App, Sev};
use crate::ui::aba_proc::ficha;
use crate::ui::draw::{Cv, R, bold, cut, fg, grid, panel, width, wrap};
use crate::ui::theme::*;
use ratatui::style::{Color, Modifier};

/// Retângulo `w` × `h` no meio de `full`, sem passar das bordas.
fn meio(full: R, w: i32, h: i32) -> R {
    let (w, h) = (w.min(full.w), h.min(full.h));
    R::new(full.x + (full.w - w) / 2, full.y + (full.h - h) / 2, w, h)
}

/// Uma coluna escura de cada lado, para a janela não emendar no texto de trás.
fn margem(cv: &mut Cv, r: R) {
    cv.fill(R::new(r.x - 1, r.y, r.w + 2, r.h), BG);
}

pub fn dialogo(cv: &mut Cv, app: &mut App, full: R) {
    let Some(d) = &app.dialog else { return };
    // terminal baixo: botões de uma linha
    let bh = if full.h >= 12 { 3 } else { 1 };
    let r = meio(full, 60.min(full.w - 2), 6 + bh);
    cv.fill(r, DIALOG_BG);
    cv.frame(r, CRIT);
    let mut c = cv.clipped(r.shrink(1, 1));
    let pid = format!(" (PID {})", d.pid);
    let (antes, depois) = if d.forcar { ("", " não respondeu.") } else { ("Encerrar ", "?") };
    let x = c.put(r.x + 3, r.y + 2, antes, fg(TEXT));
    let sobra = r.right() - 3 - x - width(&pid) - width(depois);
    let x = c.put(x, r.y + 2, &cut(&d.name, sobra), bold(WHITE));
    c.put(x, r.y + 2, &format!("{pid}{depois}"), fg(TEXT));
    if d.forcar {
        c.put(r.x + 3, r.y + 3, "Forçar pode perder o que não foi salvo.", fg(WARN));
    }

    let (l_yes, l_no) = if d.forcar { ("Forçar", "Não") } else { ("Sim, encerrar", "Não") };
    let (w_yes, w_no) = (width(l_yes) + 4, width(l_no) + 4);
    let x_no = r.right() - 3 - w_no;
    let x_yes = x_no - 2 - w_yes;
    let by = r.y + 4;
    let mut button = |x: i32, w: i32, label: &str, on: bool, color: Color, dim: Color| -> R {
        let br = R::new(x, by, w, bh);
        c.fill(br, if on { color } else { dim });
        let st = if on { bold(WHITE).add_modifier(Modifier::UNDERLINED) } else { fg(OTHER_USER) };
        c.put(x + 2, by + bh / 2, label, st);
        br
    };
    let hit_yes = button(x_yes, w_yes, l_yes, d.yes, BTN_ERR, BTN_ERR_OFF);
    let hit_no = button(x_no, w_no, l_no, !d.yes, BTN_PRI, BTN_PRI_OFF);
    app.dialog_hits = [hit_yes, hit_no];
}

pub fn avisos(cv: &mut Cv, app: &App, area: R) {
    let mut bottom = area.bottom() - 1;
    for t in app.toasts.iter().rev() {
        let w = (width(&t.text) + 5).min(area.w - 2);
        let r = R::new(area.right() - w - 1, bottom - 3, w, 3);
        if r.y < area.y || w < 6 {
            break;
        }
        cv.fill(r, HEAD[1]);
        let color = match t.sev {
            Sev::Info => ACCENT,
            Sev::Warn => WARN,
            Sev::Error => CRIT,
        };
        for k in 0..3 {
            cv.ch(r.x, r.y + k, '▌', fg(color));
        }
        cv.put_w(r.x + 2, r.y + 1, w - 3, &t.text, fg(STRONG), false);
        bottom -= 4;
    }
}

/// Detalhes do processo quando não há altura para eles embaixo da tabela.
pub fn detalhes(cv: &mut Cv, app: &mut App, full: R) {
    let Some(f) = ficha(app) else { return };
    let w = 72.min(full.w - 4);
    let cols = if w >= 56 { 2 } else { 1 };
    let linhas = (f.itens.len() as i32 + cols - 1) / cols;
    // o caminho do programa só interessa se o comando não começa com ele
    let mut textos = vec![("Comando", f.comando.clone().unwrap_or_else(|| "--".into()))];
    if let Some(p) = f.programa.filter(|p| f.comando.as_ref().is_none_or(|c| !c.starts_with(p.as_str()))) {
        textos.push(("Programa", p));
    }
    let mut ls: Vec<(&str, String)> = Vec::new();
    for (nome, txt) in textos {
        let v = wrap(&txt, w - 13);
        let n = v.len();
        for (i, mut l) in v.into_iter().take(3).enumerate() {
            if i == 2 && n > 3 {
                l.push_str(" …");
            }
            ls.push((if i == 0 { nome } else { "" }, l));
        }
    }
    let r = meio(full, w, 1 + ls.len() as i32 + 1 + linhas);
    let nome = cut(&f.nome, r.w - width(&f.direita) - 8);
    margem(cv, r);
    let p = panel(cv, r, &nome, &f.direita);
    let mut c = cv.clipped(p);
    for (i, (nome, l)) in ls.iter().enumerate() {
        c.put(p.x, p.y + i as i32, nome, fg(LABEL));
        c.put_w(p.x + 9, p.y + i as i32, p.w - 9, l, fg(STRONG), false);
    }
    grid(&mut c, R::new(p.x, p.y + ls.len() as i32 + 1, p.w, linhas), &f.itens, cols, linhas);
}

/// Uma linha da ajuda: título de seção, tecla e o que faz, ou amostra e o que quer dizer.
enum L {
    Secao(&'static str),
    Tecla(&'static str, &'static str),
    Cor(&'static str, Color, &'static str),
}

const AJUDA: [L; 21] = [
    L::Secao("Em qualquer aba"),
    L::Tecla("1 2 3 4", "troca de aba (ou clique nela)"),
    L::Tecla("?  q", "mostra esta ajuda / sai do programa"),
    L::Secao("Na aba Processos"),
    L::Tecla("↑ ↓ PgUp PgDn", "escolhe um processo (ou clique; a rodinha rola)"),
    L::Tecla("/", "busca pelo nome; Enter mantém o filtro, Esc limpa"),
    L::Tecla("o  O", "ordena por outra coluna / inverte (ou clique no título)"),
    L::Tecla("Enter", "mostra ou esconde os detalhes"),
    L::Tecla("k", "encerra o processo (pergunta antes)"),
    L::Tecla("+  -", "aumenta ou diminui a prioridade"),
    L::Tecla("t", "mostra ou esconde as threads do kernel"),
    L::Secao("Cores"),
    L::Cor("●", DOT_ON, "usando a CPU agora"),
    L::Cor("●", DOT_OFF, "parado, em segundo plano"),
    L::Cor("●", CRIT, "pesado: 50 % de um núcleo ou 10 % da RAM, ou mais"),
    L::Cor("▄▄▄", VERDE.lit, "CPU, RAM, GPU, atividade do disco, recebendo"),
    L::Cor("▄▄▄", AQUA.lit, "zram, VRAM, espaço em disco, enviando"),
    L::Cor("70 %", WARN, "quase cheio: de 70 % para cima"),
    L::Cor("90 %", CRIT, "no limite: de 90 % para cima"),
    L::Cor("███", HEAT[1], "na tabela, quanto mais claro o fundo, maior o uso"),
    L::Cor("--", DIM, "sem dado ou sem permissão (processos de outro usuário)"),
];

pub fn ajuda(cv: &mut Cv, full: R) {
    let n = AJUDA.len() as i32;
    let secoes = AJUDA.iter().filter(|l| matches!(l, L::Secao(_))).count() as i32;
    // linha em branco antes de cada seção, se houver altura
    let vao = full.h >= n + secoes + 4;
    let r = meio(full, 76, 1 + n + if vao { secoes + 1 } else { 0 });
    margem(cv, r);
    let p = panel(cv, r, "Ajuda", concat!("AeroTop ", env!("CARGO_PKG_VERSION"), " · qualquer tecla fecha"));
    let mut c = cv.clipped(p);
    let mut y = p.y;
    for l in &AJUDA {
        match l {
            L::Secao(s) => {
                y += vao as i32;
                c.put(p.x, y, s, bold(ACCENT));
            }
            L::Tecla(t, d) => {
                c.put(p.x + 1, y, t, bold(FOOT_KEY));
                c.put_w(p.x + 16, y, p.w - 16, d, fg(TEXT), false);
            }
            L::Cor(s, cor, d) => {
                c.put(p.x + 1, y, s, bold(*cor));
                c.put_w(p.x + 16, y, p.w - 16, d, fg(TEXT), false);
            }
        }
        y += 1;
    }
}
