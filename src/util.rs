//! Utilidades pequenas: leitura de arquivos com buffer reaproveitado e formatação PT-BR.
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// Lê o arquivo inteiro para `buf` (reaproveitando a memória). `false` se falhar.
/// Bytes que não são UTF-8 viram `\u{FFFD}` em vez de erro: o kernel corta o nome
/// dos processos em 15 bytes, às vezes no meio de uma letra acentuada, e o
/// processo inteiro sumia da lista.
pub fn read_into(path: &str, buf: &mut String) -> bool {
    read_limited(path, buf, u64::MAX)
}

/// Como [`read_into`], mas lê no máximo `max` bytes.
pub fn read_limited(path: &str, buf: &mut String, max: u64) -> bool {
    let mut bytes = std::mem::take(buf).into_bytes();
    bytes.clear();
    // o `take` também evita que a std pergunte o tamanho do arquivo antes de
    // ler: no /proc ele é sempre 0 e seriam duas chamadas ao sistema à toa
    let ok = File::open(path).is_ok_and(|f| f.take(max).read_to_end(&mut bytes).is_ok());
    if !ok {
        bytes.clear();
    }
    *buf = String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    ok
}

/// Primeira linha de um arquivo pequeno do /sys, sem espaços nas pontas.
/// `None` se não der para ler ou se estiver vazia.
pub fn read_word(path: &str, buf: &mut String) -> Option<String> {
    if !read_into(path, buf) {
        return None;
    }
    let l = buf.lines().next().unwrap_or("").trim();
    (!l.is_empty()).then(|| limpa(l))
}

/// Troca por `·` o que mexeria no terminal (ESC, quebra de linha…) ou
/// inverteria o texto na tela (marcas de direção do Unicode). Para textos que
/// vêm de fora: linha de comando, nome da rede, caminhos.
pub fn limpa(s: &str) -> String {
    let ruim = |c: char| c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.chars().map(|c| if ruim(c) { '·' } else { c }).collect()
}

/// Desfaz os escapes `\040` (octal, do mountinfo) e `\x20` (hexadecimal, do
/// udev e do systemd).
pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        // as duas formas têm 4 bytes: \ooo e \xhh
        let cod = (b[i] == b'\\').then(|| b.get(i + 1..i + 4)).flatten().and_then(|e| std::str::from_utf8(e).ok()).and_then(|e| {
            match e.strip_prefix('x') {
                Some(h) => u8::from_str_radix(h, 16).ok(),
                None => u8::from_str_radix(e, 8).ok(),
            }
        });
        out.push(cod.unwrap_or(b[i]));
        i += if cod.is_some() { 4 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Hora local de um instante (segundos desde 1970).
pub fn local_time(epoch: i64) -> Option<libc::tm> {
    // o tipo vem do localtime_r: o nome time_t está marcado como obsoleto na musl
    let t = epoch as _;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: os dois ponteiros valem durante a chamada; o tm só é lido se ela deu certo.
    unsafe { if libc::localtime_r(&t, tm.as_mut_ptr()).is_null() { None } else { Some(tm.assume_init()) } }
}

/// Início curto: só a hora se foi hoje ("13:36"), senão com o dia ("23/12 13:36")
/// e o ano se for outro ("23/12/2025 13:36").
pub fn fmt_start(epoch: i64, now: i64) -> Option<String> {
    let (t, n) = (local_time(epoch)?, local_time(now)?);
    let hora = format!("{:02}:{:02}", t.tm_hour, t.tm_min);
    let dia = format!("{:02}/{:02}", t.tm_mday, t.tm_mon + 1);
    Some(if t.tm_year != n.tm_year {
        format!("{dia}/{} {hora}", t.tm_year + 1900)
    } else if t.tm_yday != n.tm_yday {
        format!("{dia} {hora}")
    } else {
        hora
    })
}

pub fn read_int(path: &str, buf: &mut String) -> Option<i64> {
    if !read_into(path, buf) {
        return None;
    }
    buf.trim().parse().ok()
}

/// Número no formato brasileiro (vírgula decimal).
pub fn br(x: f64, nd: usize) -> String {
    format!("{:.*}", nd, x).replace('.', ",")
}

pub fn fmt_bytes(n: f64) -> String {
    const UNITS: [(&str, f64, usize); 3] = [("GB", (1u64 << 30) as f64, 2), ("MB", (1u64 << 20) as f64, 1), ("KB", (1u64 << 10) as f64, 1)];
    for (unit, div, nd) in UNITS {
        if n >= div {
            return format!("{} {}", br(n / div, nd), unit);
        }
    }
    format!("{} B", n as i64)
}

/// Tempo ligado curto: "3 d 4 h", "4 h 12 min", "12 min".
pub fn fmt_uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m} min")
    } else {
        format!("{m} min")
    }
}

/// Arredondamento igual ao `round()` do Python (meio vai para o par).
pub fn pyround(x: f64) -> i64 {
    x.round_ties_even() as i64
}

pub fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

pub fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Abre um pidfd: uma referência ao processo que não passa a apontar para
/// outro se o PID for reaproveitado (Linux 5.3+). `Err` traz o errno.
pub fn pidfd_open(pid: i32) -> Result<OwnedFd, i32> {
    // SAFETY: a syscall só recebe inteiros.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(errno());
    }
    // SAFETY: a syscall acabou de criar esse fd e ninguém mais o tem.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// Manda o sinal `sig` pelo pidfd. `Err` traz o errno.
pub fn pidfd_kill(fd: &OwnedFd, sig: i32) -> Result<(), i32> {
    // SAFETY: fd é um pidfd válido enquanto `fd` existir; siginfo nulo = igual ao kill().
    let r = unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), sig, std::ptr::null::<libc::siginfo_t>(), 0) };
    if r == 0 { Ok(()) } else { Err(errno()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_into_aceita_bytes_que_nao_sao_utf8() {
        // "atualiza-ção" cortado no meio do 'ç'
        let p = std::env::temp_dir().join(format!("aerotop-teste-utf8-{}", std::process::id()));
        std::fs::write(&p, b"7 (atualiza-\xc3) S 1").unwrap();
        let mut buf = String::from("lixo de antes");
        assert!(read_into(p.to_str().unwrap(), &mut buf));
        assert_eq!(buf, "7 (atualiza-\u{FFFD}) S 1");
        assert!(read_limited(p.to_str().unwrap(), &mut buf, 5));
        assert_eq!(buf, "7 (at");
        std::fs::remove_file(&p).unwrap();
        assert!(!read_into(p.to_str().unwrap(), &mut buf));
        assert_eq!(buf, "");
    }

    #[test]
    fn limpa_tira_sequencias_de_escape() {
        assert_eq!(limpa("a\x1b]2;x\x07\nb\u{9b}\u{202e}ç"), "a·]2;x··b··ç");
    }

    #[test]
    fn unescape_desfaz_octal_e_hexadecimal() {
        assert_eq!(unescape(r"/mnt/Meus\040Jogos"), "/mnt/Meus Jogos");
        assert_eq!(unescape(r"SSD\x20120GB\x20\x20"), "SSD 120GB  ");
        assert_eq!(unescape(r"a\ç\04"), r"a\ç\04");
    }

    #[test]
    fn fmt_start_mostra_so_o_que_precisa() {
        // meio-dia de um dia no meio do ano: longe de virada de dia em qualquer fuso
        let agora = 1_781_697_600;
        assert_eq!(fmt_start(agora, agora).unwrap().len(), "13:36".len());
        assert_eq!(fmt_start(agora - 3 * 86_400, agora).unwrap().len(), "23/12 13:36".len());
        assert_eq!(fmt_start(agora - 400 * 86_400, agora).unwrap().len(), "23/12/2025 13:36".len());
    }

    #[test]
    fn br_usa_virgula() {
        assert_eq!(br(2.34, 1), "2,3");
        assert_eq!(br(2.0, 2), "2,00");
    }

    #[test]
    fn fmt_bytes_escolhe_a_unidade() {
        assert_eq!(fmt_bytes(512.0), "512 B");
        assert_eq!(fmt_bytes(1536.0), "1,5 KB");
        assert_eq!(fmt_bytes(5.0 * 1048576.0), "5,0 MB");
        assert_eq!(fmt_bytes(3.0 * 1073741824.0), "3,00 GB");
    }

    #[test]
    fn fmt_uptime_mostra_as_duas_maiores_unidades() {
        assert_eq!(fmt_uptime(59), "0 min");
        assert_eq!(fmt_uptime(4 * 3600 + 12 * 60 + 30), "4 h 12 min");
        assert_eq!(fmt_uptime(3 * 86_400 + 4 * 3600 + 59 * 60), "3 d 4 h");
    }

    #[test]
    fn pyround_arredonda_meio_para_o_par() {
        assert_eq!([0.5, 1.5, 2.5, 2.6, -0.5].map(pyround), [0, 2, 2, 3, 0]);
    }

    #[test]
    fn pidfd_encerra_o_processo_certo() {
        let mut filho = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let fd = pidfd_open(filho.id() as i32).unwrap();
        pidfd_kill(&fd, libc::SIGTERM).unwrap();
        let status = filho.wait().unwrap();
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGTERM));
        // depois de recolhido, o pidfd não encontra mais o processo
        assert_eq!(pidfd_kill(&fd, libc::SIGTERM), Err(libc::ESRCH));
    }
}
