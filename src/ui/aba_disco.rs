//! Aba 4: Disco e Rede.
use crate::app::App;
use crate::collect::disk::DiskDev;
use crate::collect::net::{Nic, NicKind};
use crate::ui::comum::*;
use crate::ui::draw::{Cv, Graph, Item, R, auto_scale, bold, fg, graph, grid, hbar, panel, scale_label, width};
use crate::ui::theme::*;
use crate::util::br;
use std::collections::VecDeque;

pub fn desenha(cv: &mut Cv, app: &App, t: &Tela) {
    let r = t.r;
    if t.minima() {
        let nic = app.net.main();
        let itens = [
            Bloco::pct("Disco", app.disk.active(), &VERDE),
            bloco_taxa(app, "▼ Rede", nic.and_then(|n| n.rx), auto_scale(&app.hist.rx, 60), &VERDE),
            bloco_taxa(app, "▲ Rede", nic.and_then(|n| n.tx), auto_scale(&app.hist.tx, 60), &AQUA),
        ];
        return so_blocos(cv, r, &itens);
    }
    let vao = t.vao();
    let hd = if t.alto { 22 + (r.h - 37) / 2 } else { (r.h * 4 + 3) / 7 };
    disco(cv, app, t, R::new(r.x, r.y, r.w, hd));
    rede(cv, app, t, R::new(r.x, r.y + hd + vao, r.w, r.h - hd - vao));
}

// ───────────────────────── disco ─────────────────────────
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum C {
    Disp,
    Modelo,
    Tipo,
    Montado,
    Ativo,
    Leitura,
    Gravacao,
    Ops,
    Resposta,
    Espaco,
}

/// Colunas da tabela de discos e a largura de cada uma, com o vão já incluído.
fn colunas(w: i32) -> Vec<(C, i32)> {
    let mut v = if w >= 94 {
        vec![
            (C::Disp, 6),
            (C::Modelo, 20),
            (C::Tipo, 6),
            (C::Montado, 15),
            (C::Ativo, 16),
            (C::Leitura, 12),
            (C::Gravacao, 12),
            (C::Espaco, 27),
        ]
    } else {
        vec![(C::Disp, 5), (C::Modelo, 18), (C::Montado, 15), (C::Ativo, 8), (C::Leitura, 11), (C::Gravacao, 11), (C::Espaco, 6)]
    };
    if w >= 150 {
        v.splice(7..7, [(C::Ops, 13), (C::Resposta, 12)]);
    }
    let soma = |v: &[(C, i32)]| v.iter().map(|c| c.1).sum::<i32>();
    // falta espaço: some o tipo, depois encolhem os textos e, no fim, some o modelo
    if soma(&v) > w {
        v.retain(|c| c.0 != C::Tipo);
    }
    for (c, min) in [(C::Modelo, 12), (C::Montado, 11), (C::Leitura, 11), (C::Gravacao, 11)] {
        let falta = (soma(&v) - w).max(0);
        if let Some(x) = v.iter_mut().find(|x| x.0 == c) {
            x.1 -= falta.min(x.1 - min);
        }
    }
    if soma(&v) > w {
        v.retain(|c| c.0 != C::Modelo);
    }
    // sobra espaço: vai para os textos, que são os que mais cortam
    let sobra = (w - soma(&v)).max(0);
    let n = v.len() as i32;
    for (i, x) in v.iter_mut().enumerate() {
        x.1 += match x.0 {
            C::Modelo => sobra * 3 / 10,
            C::Montado => sobra * 3 / 10,
            C::Disp | C::Espaco => 0,
            _ => sobra * 4 / 10 / (n - 4).max(1),
        } * (i > 0) as i32;
    }
    v
}

fn titulo(c: C, larg: i32) -> &'static str {
    match c {
        C::Disp if larg < 6 => "Disp",
        C::Disp => "Disp.",
        C::Modelo => "Modelo",
        C::Tipo => "Tipo",
        C::Montado => "Montado em",
        C::Ativo => "Ativo",
        C::Leitura => "Leitura",
        C::Gravacao => "Gravação",
        C::Ops => "Operações",
        C::Resposta => "Resposta",
        C::Espaco => "Espaço",
    }
}

fn disco(cv: &mut Cv, app: &App, t: &Tela, r: R) {
    let d = &app.disk;
    let mut opcoes = Vec::new();
    if let Some((_, rd, wr)) = d.rate {
        let taxas = format!("Leitura {} · Gravação {}", taxa(rd), taxa(wr));
        if let Some(p) = app.psi.io.filter(|_| t.largo) {
            opcoes.push(format!("Pressão {} % · {taxas}", br(p.some, 1)));
        }
        opcoes.push(taxas);
    } else {
        opcoes.push("--".into());
    }
    let p = panel(cv, r, "Disco", &cabe(sobra(r, "Disco"), &opcoes));
    let mut cv = cv.clipped(p);

    // tabela embaixo: um terço do painel, no máximo, para o gráfico não sumir
    let max = if t.r.h < 18 { 0 } else { (p.h / 3).max(4) };
    let n = (d.list.len() as i32).min(max);
    let baixo = if n > 0 { 1 + n + t.vao() } else { 0 };
    let (m, g) = divide(t, R::new(p.x, p.y, p.w, p.h - baixo));
    let ocupado = d.busiest().filter(|b| b.active.is_some_and(|a| a >= 0.5)).map(|b| format!("Ativo {}", b.name));
    let nome = ocupado.filter(|n| width(n) <= m.w).unwrap_or_else(|| "Ativo".into());
    medidor(&mut cv, m, d.active(), &nome, &VERDE);
    graph(&mut cv, g, &Graph { data: &app.hist.disco, max: 100.0, pal: &VERDE, total: app.tiques, axis: t.alto });
    if d.list.is_empty() {
        cv.put_c(g.x, g.y + g.h / 2, g.w, "Nenhum disco físico encontrado", fg(LABEL));
    }
    if n == 0 {
        return;
    }

    let cols = colunas(p.w);
    let y = p.bottom() - n - 1;
    let mut x = p.x;
    for (c, w) in &cols {
        cv.put(x, y, titulo(*c, *w), bold(LABEL));
        x += w;
    }
    let mut lista: Vec<&DiskDev> = d.list.iter().collect();
    let cabem = n as usize;
    if lista.len() > cabem {
        // não cabem todos: os mais ocupados primeiro
        lista.sort_by(|a, b| b.active.unwrap_or(-1.0).total_cmp(&a.active.unwrap_or(-1.0)));
    }
    for (i, d) in lista.iter().take(cabem).enumerate() {
        let ry = y + 1 + i as i32;
        if i + 1 == cabem && lista.len() > cabem {
            cv.put(p.x, ry, &format!("+{} discos", lista.len() - i), fg(LABEL));
            break;
        }
        let mut x = p.x;
        for (c, w) in &cols {
            // o vão entre as colunas é de pelo menos 1; a última não precisa dele
            celula(&mut cv, d, *c, x, ry, w - (*c != C::Espaco) as i32);
            x += w;
        }
    }
}

fn celula(cv: &mut Cv, d: &DiskDev, c: C, x: i32, y: i32, w: i32) {
    let mut txt = |s: Option<String>| match s {
        Some(s) => cv.put_w(x, y, w, &s, fg(TEXT), false),
        None => cv.put_w(x, y, w, "--", fg(DIM), false),
    };
    match c {
        C::Disp => cv.put_w(x, y, w, &d.name, bold(WHITE), false),
        C::Modelo => txt(d.model.clone()),
        C::Tipo => txt(Some(d.kind.label().into())),
        C::Leitura => txt(d.read.map(taxa)),
        C::Gravacao => txt(d.write.map(taxa)),
        C::Ops => txt(d.ops.map(|v| format!("{v:.0}/s"))),
        // sem operação nenhuma não há tempo para medir
        C::Resposta => txt(d.resp_ms.map(|v| format!("{} ms", br(v, 1)))),
        C::Montado => match &d.mounts[..] {
            [] => cv.put_w(x, y, w, "não montado", fg(DIM), false),
            [m] => txt(Some(m.path.clone())),
            [m, resto @ ..] => {
                // o caminho encolhe, a contagem das outras partições não
                let mais = format!(" +{}", resto.len());
                let pw = width(&m.path).min(w - width(&mais));
                cv.put_w(x, y, pw, &m.path, fg(TEXT), false);
                cv.put(x + pw, y, &mais, fg(DIM));
            }
        },
        C::Ativo => {
            let bw = if w >= 14 { 7 } else { 0 };
            hbar(cv, x, y, bw, d.active, VERDE.lit, VERDE.off);
            let a = d.active.unwrap_or(0.0);
            let st = if d.active.is_some() { fg(nivel(a, STRONG)) } else { fg(DIM) };
            cv.put(x + bw + (bw > 0) as i32, y, &d.active.map_or("--".into(), pct), st);
        }
        C::Espaco => {
            let s = d.space();
            let p = s.map(|s| 100.0 * s.used as f64 / s.total.max(1) as f64);
            let cor = nivel(p.unwrap_or(0.0), TEXT);
            if w < 20 {
                return cv.put_w(x, y, w, &p.map_or("--".into(), pct), fg(if p.is_some() { cor } else { DIM }), false);
            }
            if p.is_some() {
                hbar(cv, x, y, 8, p, AQUA.lit, AQUA.off);
            }
            // sem partição montada só se sabe o tamanho
            cv.put(x + 9, y, &s.map_or_else(|| tam(d.size), |s| de(s.used, s.total)), fg(if p.is_some() { cor } else { DIM }));
        }
    }
}

// ───────────────────────── rede ─────────────────────────
fn rede(cv: &mut Cv, app: &App, t: &Tela, r: R) {
    let nic = app.net.main();
    let direita = match nic {
        Some(n) => {
            let base = format!("{} {}", n.kind.label(), n.name);
            n.ipv4.map_or(format!("{base} · sem endereço IPv4"), |ip| format!("{base} · {ip}"))
        }
        None => "sem adaptador".into(),
    };
    let p = panel(cv, r, "Rede", &cabe(sobra(r, "Rede"), &[direita]));
    let mut cv = cv.clipped(p);
    let linhas = if t.r.h >= 18 { 2 } else { 0 };
    let baixo = if linhas > 0 { linhas + t.vao() } else { 0 };
    let gw = (p.w - 2) / 2;
    let h = p.h - baixo;
    let ge = R::new(p.x, p.y, gw, h);
    let gd = R::new(p.x + gw + 2, p.y, p.w - gw - 2, h);
    sentido(&mut cv, app, ge, ("▼ Recebendo", nic.and_then(|n| n.rx), &app.hist.rx, &VERDE), t.alto);
    sentido(&mut cv, app, gd, ("▲ Enviando", nic.and_then(|n| n.tx), &app.hist.tx, &AQUA), t.alto);

    let mut itens = detalhes_rede(nic);
    let mut cols = 3;
    let outras: Vec<&Nic> = app.net.nics().filter(|n| nic.is_none_or(|m| m.name != n.name)).collect();
    if p.w >= 110 && !outras.is_empty() {
        cols = 4;
        for n in outras.into_iter().take(2) {
            itens.push(item(&n.name, n.rx.zip(n.tx).map(|(a, b)| taxa(a + b))));
        }
    }
    grid(&mut cv, R::new(p.x, p.bottom() - linhas, p.w, linhas), &itens, cols, linhas);
}

/// Título com a velocidade de agora, a escala e o gráfico de um sentido.
fn sentido(cv: &mut Cv, app: &App, r: R, (nome, v, hist, pal): (&str, Option<f64>, &VecDeque<f64>, &Pal), eixo: bool) {
    let max = auto_scale(hist, r.w);
    let fim = cv.put(r.x, r.y, &format!("{nome} {}", v.map_or("--".into(), taxa)), bold(pal.top));
    let esc = cabe(r.right() - fim - 1, &[format!("escala {}", scale_label(max)), scale_label(max)]).into_owned();
    cv.put(r.right() - width(&esc), r.y, &esc, fg(DIM));
    graph(cv, R::new(r.x, r.y + 1, r.w, r.h - 1), &Graph { data: hist, max, pal, total: app.tiques, axis: eixo });
}

fn detalhes_rede(nic: Option<&Nic>) -> Vec<Item<'static>> {
    let wifi = nic.is_none_or(|n| n.kind == NicKind::Wifi);
    let veloc = nic.and_then(|n| n.speed).map(|s| {
        let m = s as f64 / 1e6;
        if m >= 1000.0 { format!("{} Gbit/s", br(m / 1000.0, (m % 1000.0 != 0.0) as usize)) } else { format!("{m:.0} Mbit/s") }
    });
    let mut v = if wifi {
        vec![item("Rede", nic.and_then(|n| n.ssid.clone())), item("Sinal", nic.and_then(|n| n.signal).map(pct))]
    } else {
        vec![item("Tipo", nic.map(|n| n.kind.label().into())), item("Uso do link", nic.and_then(|n| n.util()).map(pct))]
    };
    v.extend([
        item("Velocidade", veloc),
        item("Total recebido", nic.map(|n| tam(n.rx_total))),
        item("Total enviado", nic.map(|n| tam(n.tx_total))),
        item("Descartados", nic.map(|n| n.drops.to_string())),
    ]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colunas_de_disco_cabem_em_qualquer_largura() {
        for w in 54..300 {
            let v = colunas(w);
            assert!(v.iter().map(|c| c.1).sum::<i32>() <= w, "{w}: {v:?}");
            assert!(v.iter().all(|c| c.1 >= 5));
            assert_eq!((v[0].0, v.last().unwrap().0), (C::Disp, C::Espaco));
        }
        // as larguras do desenho de referência (120 e 80 colunas de tela)
        assert_eq!(colunas(114).iter().map(|c| c.1).collect::<Vec<_>>(), [6, 20, 6, 15, 16, 12, 12, 27]);
        assert_eq!(colunas(74).iter().map(|c| c.1).collect::<Vec<_>>(), [5, 18, 15, 8, 11, 11, 6]);
    }
}
