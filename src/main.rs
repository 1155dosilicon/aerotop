//! AeroTop — monitor do sistema no terminal (versão em Rust).
//!
//! Abas: CPU e Memória, GPU, Processos, Disco e Rede, com medidores e gráficos
//! no estilo do Windows 7. Teclas: 1 a 4 trocam de aba, ? mostra a ajuda, q sai.
mod app;
mod collect;
mod ui;
mod util;

use anyhow::{Context, Result};
use app::{App, Tab};
use crossterm::event::{self, Event, KeyEventKind};
use std::io::{IsTerminal, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::process::ExitCode;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

// Só cliques e rodinha (sem movimento do mouse, que acordaria o programa à toa).
const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1006h";
const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1000l";
/// Volta o fundo do terminal para a cor do tema dele (OSC 111).
const BG_RESET: &str = "\x1b]111\x1b\\";

/// Pinta o fundo do terminal com o do AeroTop (OSC 11): a margem do terminal
/// (o `window_padding` do kitty, a sobra de pixels) fica fora das células e
/// mostraria a cor do tema em volta da tela. Só nos terminais que sabidamente
/// voltam a cor com o OSC 111; nos outros, a cor ficaria trocada depois de sair.
/// Dentro do tmux/screen não: ele não repassa a sequência para o terminal de fora.
fn bg_osc(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |k: &str| env(k).is_some_and(|v| !v.is_empty());
    let term = env("TERM").unwrap_or_default();
    if set("TMUX") || set("STY") || term.starts_with("screen") || term.starts_with("tmux") {
        return None;
    }
    let prog = env("TERM_PROGRAM").unwrap_or_default();
    let ok = set("KITTY_WINDOW_ID")
        || set("ALACRITTY_WINDOW_ID")
        || set("WEZTERM_PANE")
        || set("GHOSTTY_RESOURCES_DIR")
        || matches!(term.as_str(), "xterm-kitty" | "alacritty" | "foot" | "foot-extra" | "xterm-ghostty" | "wezterm")
        || matches!(prog.as_str(), "WezTerm" | "ghostty");
    ok.then(|| format!("\x1b]11;#{:06x}\x1b\\", ui::theme::BG_HEX))
}

const AJUDA: &str = "\
AeroTop — monitor do sistema no terminal

Uso: aerotop [OPÇÃO]

  (sem opção)          abre o monitor
  --ram                lê o tipo e a velocidade da memória (pede a senha)
  --dump [LARGxALT]    escreve as abas como texto e sai (padrão: 120x40)
  -h, --help           mostra esta ajuda
  -V, --version        mostra a versão";

/// O que a linha de comando pediu.
#[derive(Debug, PartialEq, Eq)]
enum Cmd {
    Abrir,
    Ram,
    Dump(u16, u16),
    Ajuda,
    Versao,
}

/// Lê as opções. O erro já vem pronto para mostrar.
fn parse_args(args: &[String]) -> std::result::Result<Cmd, String> {
    let mut cmd = Cmd::Abrir;
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        cmd = match a.as_str() {
            // ajuda e versão valem mesmo com outra opção depois
            "-h" | "--help" => return Ok(Cmd::Ajuda),
            "-V" | "--version" => return Ok(Cmd::Versao),
            "--ram" => Cmd::Ram,
            "--dump" => match it.next_if(|v| !v.starts_with('-')) {
                Some(v) => {
                    let (w, h) = tamanho(v).ok_or_else(|| format!("tamanho inválido: {} (exemplo: 120x40)", util::limpa(v)))?;
                    Cmd::Dump(w, h)
                }
                None => Cmd::Dump(120, 40),
            },
            _ => return Err(format!("opção desconhecida: {}", util::limpa(a))),
        };
    }
    Ok(cmd)
}

/// "120x40" → (120, 40). O teto evita alocar uma tela gigante por engano.
fn tamanho(v: &str) -> Option<(u16, u16)> {
    let (w, h) = v.split_once('x')?;
    let lado = |s: &str| s.parse::<u16>().ok().filter(|n| (1..=1000).contains(n));
    Some((lado(w)?, lado(h)?))
}

/// Sinal que pediu para sair (0 = nenhum).
static SINAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn ao_sinal(sig: libc::c_int) {
    SINAL.store(sig, Ordering::Relaxed);
    // Rede de segurança: se em 2 s o programa não saiu, o SIGALRM encerra. Com
    // a janela do terminal fechada o crossterm fica preso lendo "fim de
    // arquivo" sem parar, e o programa ficaria para trás gastando um núcleo.
    // SAFETY: alarm pode ser chamada dentro de um tratador de sinal.
    unsafe { libc::alarm(2) };
}

/// SIGTERM, SIGHUP e SIGINT passam pelo caminho normal de saída: sem isso o
/// terminal ficaria em modo raw, na tela alternativa e com o mouse capturado.
fn trata_sinais() {
    for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        // SAFETY: sigaction com estruturas zeradas e preenchidas aqui; o
        // tratador só usa um atômico e o alarm.
        unsafe {
            let mut antes: libc::sigaction = std::mem::zeroed();
            // sinal ignorado por quem abriu (nohup): continua ignorado
            if libc::sigaction(sig, std::ptr::null(), &mut antes) != 0 || antes.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = ao_sinal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESTART;
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

/// Escreve no terminal sem parar o programa se ele já tiver sumido (o
/// `print!` entraria em pânico).
fn escreve(txt: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout();
    out.write_all(txt.as_bytes())?;
    out.flush()
}

fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    match parse_args(&args) {
        Err(e) => {
            eprintln!("aerotop: {e}\nVeja as opções com: aerotop --help");
            Ok(ExitCode::from(2))
        }
        Ok(Cmd::Ajuda) => {
            let _ = escreve(&format!("{AJUDA}\n"));
            Ok(ExitCode::SUCCESS)
        }
        Ok(Cmd::Versao) => {
            let _ = escreve(concat!("aerotop ", env!("CARGO_PKG_VERSION"), "\n"));
            Ok(ExitCode::SUCCESS)
        }
        // erro numa linha só, em português ("não consegui gravar X: Permission denied")
        Ok(Cmd::Ram) => Ok(ram_cmd().unwrap_or_else(|e| {
            eprintln!("{e:#}");
            ExitCode::FAILURE
        })),
        Ok(Cmd::Dump(w, h)) => dump(w, h).map(|()| ExitCode::SUCCESS),
        Ok(Cmd::Abrir) => abrir(),
    }
}

/// Dá para desenhar e ler teclas? Com a entrada redirecionada o crossterm lê o
/// teclado pelo /dev/tty.
fn tem_terminal() -> bool {
    std::io::stdout().is_terminal() && (std::io::stdin().is_terminal() || std::fs::File::open("/dev/tty").is_ok())
}

fn abrir() -> Result<ExitCode> {
    if !tem_terminal() {
        eprintln!("O AeroTop precisa de um terminal para abrir. Para ver em texto: aerotop --dump");
        return Ok(ExitCode::FAILURE);
    }
    let mut app = App::new();
    let bg = bg_osc(|k| std::env::var(k).ok());
    let reset = if bg.is_some() { BG_RESET } else { "" };
    trata_sinais();
    let mut term = match ratatui::try_init() {
        Ok(t) => t,
        Err(e) => {
            // pode ter parado no meio (modo raw ligado, tela alternativa não)
            let _ = ratatui::try_restore();
            eprintln!("Não consegui preparar o terminal: {e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = escreve(&format!("{MOUSE_OFF}{reset}"));
        hook(info);
    }));
    // daqui até o restore nada pode sair com `?` direto: o terminal ficaria
    // em modo raw e na tela alternativa
    let res = escreve(&format!("{MOUSE_ON}{}", bg.as_deref().unwrap_or("")))
        .map_err(anyhow::Error::from)
        .and_then(|()| main_loop(&mut term, &mut app));
    let _ = escreve(&format!("{MOUSE_OFF}{reset}"));
    let _ = ratatui::try_restore();
    // Sem passar pelo fim do `term`: ele devolve o cursor, mas avisa no stderr
    // se falhar, e com o terminal fechado isso é um pânico.
    let _ = escreve("\x1b[?25h");
    std::mem::forget(term);
    let sinal = SINAL.load(Ordering::Relaxed);
    if sinal != 0 {
        std::process::exit(128 + sinal);
    }
    res.map(|()| ExitCode::SUCCESS)
}

/// Dorme até chegar tecla, sinal ou o prazo. `false` = o terminal foi fechado.
/// O crossterm não percebe o fechamento: fica lendo "fim de arquivo" sem parar,
/// e quem ignora o SIGHUP (nohup) gastaria um núcleo inteiro para sempre.
fn espera(tty: RawFd, prazo: Duration) -> bool {
    // para cima: com 0 ms o laço giraria à toa no último milissegundo
    let ms = prazo.as_micros().div_ceil(1000).min(60_000) as i32;
    let mut p = libc::pollfd { fd: tty, events: libc::POLLIN, revents: 0 };
    // SAFETY: um único pollfd válido. Um sinal (até o de tamanho da janela)
    // interrompe a espera, e quem chama olha o que mudou.
    unsafe { libc::poll(&mut p, 1, ms) };
    p.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0
}

fn main_loop(term: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    // o mesmo que o crossterm lê: a entrada padrão ou, redirecionada, o /dev/tty
    let tty = if std::io::stdin().is_terminal() { None } else { Some(std::fs::File::open("/dev/tty")?) };
    let tty = tty.as_ref().map_or(libc::STDIN_FILENO, |t| t.as_raw_fd());
    let second = Duration::from_secs(1);
    let mut next_tick = Instant::now() + Duration::from_millis(250);
    let mut dirty = true;
    loop {
        if SINAL.load(Ordering::Relaxed) != 0 {
            return Ok(());
        }
        // Só desenha quando algo mudou: tick, tecla, clique ou resize.
        if dirty {
            term.draw(|f| ui::view::draw(f, app))?;
            dirty = false;
        }
        let now = Instant::now();
        let mut deadline = next_tick;
        if let Some(t) = app.next_toast_expiry() {
            deadline = deadline.min(t);
        }
        if app.pending > 0 {
            deadline = deadline.min(now + Duration::from_millis(150));
        }
        if !espera(tty, deadline.saturating_duration_since(now)) {
            // o mesmo código de saída de quem recebe o SIGHUP
            let _ = SINAL.compare_exchange(0, libc::SIGHUP, Ordering::Relaxed, Ordering::Relaxed);
            return Ok(());
        }
        if event::poll(Duration::ZERO)? {
            loop {
                match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => {
                        if app.on_key(k) {
                            return Ok(());
                        }
                        dirty = true;
                    }
                    Event::Mouse(m) => dirty |= app.on_mouse(m),
                    Event::Resize(..) => dirty = true,
                    _ => {}
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        let now = Instant::now();
        if now >= next_tick {
            app.tick();
            dirty = true;
            next_tick += second;
            if next_tick <= now {
                next_tick = now + second; // ficou para trás (suspensão, etc.)
            }
        }
        dirty |= app.expire_toasts(now);
        if app.pending > 0 {
            dirty |= app.drain_jobs();
        }
    }
}

/// `aerotop --ram`: guarda a saída do dmidecode (precisa de senha) em cache.
fn ram_cmd() -> Result<ExitCode> {
    let falha = |msg: String| {
        eprintln!("{msg}");
        Ok(ExitCode::FAILURE)
    };
    let Some(dmi) = find_dmidecode(std::env::var_os("PATH").as_deref(), |p| p.is_file()) else {
        return falha("Não achei o dmidecode. Instale o pacote dmidecode e tente de novo.".into());
    };
    // SAFETY: geteuid não tem pré-condições.
    let root = unsafe { libc::geteuid() } == 0;
    // decide antes de pedir a senha: se não der para saber onde gravar, nem pede
    let dest = cache_dest(root, |v| std::env::var(v).ok(), user_home)?;
    let out = if root {
        std::process::Command::new(&dmi).args(["-t", "memory"]).output()
    } else {
        std::process::Command::new("pkexec").arg(&dmi).args(["-t", "memory"]).output()
    };
    let o = match out {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            return falha(ram_exec_error(root, &dmi, o.status.code(), &err));
        }
        Err(e) if !root => return falha(format!("Não consegui rodar o pkexec: {e} (tente: sudo aerotop --ram)")),
        Err(e) => return falha(format!("Não consegui rodar o {}: {e}", dmi.display())),
    };
    // a parte que precisa de root acabou: volta a ser o usuário antes de
    // mexer na pasta dele (assim nada é criado como root nem segue atalhos como root)
    let home = match dest {
        CacheDest::Caller { uid, gid, home } => {
            drop_to(uid, gid).context("não consegui voltar a ser o usuário que chamou")?;
            home
        }
        CacheDest::Me { home } => home,
    };
    let dir = format!("{home}/.cache/aerotop");
    std::fs::create_dir_all(&dir).with_context(|| format!("não consegui criar {dir}"))?;
    let file = format!("{dir}/dmidecode-memory.txt");
    let mut mem = collect::sys::Mem::default();
    mem.sample();
    // a RAM que o kernel vê hoje vai junto: é com ela que se percebe, depois,
    // que os pentes mudaram
    let mut txt = collect::sys::ram_cache_header(mem.total).into_bytes();
    txt.extend_from_slice(&o.stdout);
    std::fs::write(&file, &txt).with_context(|| format!("não consegui gravar {file}"))?;
    println!("RAM: {}", collect::sys::ram_info_from(&home, mem.total));
    Ok(ExitCode::SUCCESS)
}

/// Procura o executável `dmidecode` nos caminhos padrão (incluindo sbin, que no
/// Debian não entra no PATH de usuário comum) e depois nos diretórios do PATH.
fn find_dmidecode(path_var: Option<&std::ffi::OsStr>, exists: impl Fn(&std::path::Path) -> bool) -> Option<std::path::PathBuf> {
    const PADRAO: [&str; 4] = ["/usr/sbin/dmidecode", "/sbin/dmidecode", "/usr/bin/dmidecode", "/bin/dmidecode"];
    if let Some(p) = PADRAO.into_iter().map(std::path::PathBuf::from).find(|p| exists(p)) {
        return Some(p);
    }
    path_var
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join("dmidecode"))
        .find(|p| exists(p))
}

/// Monta a mensagem de erro quando o `pkexec` ou o `dmidecode` falha.
fn ram_exec_error(root: bool, dmi: &std::path::Path, code: Option<i32>, stderr: &str) -> String {
    let err = stderr.trim();
    if !root && code == Some(126) {
        return "Não consegui ler: a senha foi cancelada.".into();
    }
    if !root && code == Some(127) {
        // o pkexec devolve 127 tanto quando a autorização falha quanto quando
        // falta o agente do polkit ou ocorre outro erro — mantém o stderr visível
        return if err.is_empty() {
            "Não consegui ler: a senha foi recusada.".into()
        } else {
            format!("Não consegui ler: a senha foi recusada ou o pkexec falhou: {err}")
        };
    }
    let dmi = dmi.display();
    if !err.is_empty() {
        format!("Não consegui ler a memória com o {dmi}: {err}")
    } else if let Some(c) = code {
        format!("Não consegui ler a memória com o {dmi} (código {c}).")
    } else {
        format!("Não consegui ler a memória com o {dmi}.")
    }
}

/// Em nome de quem e em que pasta pessoal o `--ram` grava o cache.
#[derive(Debug, PartialEq, Eq)]
enum CacheDest {
    /// root a pedido de outro usuário (pkexec/sudo): volta a ser ele antes de gravar
    Caller { uid: u32, gid: u32, home: String },
    /// o próprio usuário (ou root de verdade, sem ninguém por trás)
    Me { home: String },
}

/// Decide o [`CacheDest`]. `var` lê variáveis de ambiente e `lookup` acha
/// (pasta pessoal, grupo) de um uid; ficam de fora para os testes.
fn cache_dest(root: bool, var: impl Fn(&str) -> Option<String>, lookup: impl Fn(u32) -> Option<(String, u32)>) -> Result<CacheDest> {
    // rodando como root (pkexec/sudo na frente): o cache vai para quem chamou
    let caller = if root { ["PKEXEC_UID", "SUDO_UID"].into_iter().find_map(|v| var(v)?.parse::<u32>().ok()) } else { None };
    if let Some(uid) = caller {
        // sem achar o usuário não dá para largar o root: gravar como root no
        // $HOME (que com sudo pode ser a pasta dele) é justamente o que se evita
        let (home, gid) = lookup(uid).with_context(|| format!("não achei a pasta pessoal do usuário {uid}"))?;
        return Ok(CacheDest::Caller { uid, gid, home });
    }
    match var("HOME").filter(|h| !h.is_empty()) {
        Some(home) => Ok(CacheDest::Me { home }),
        None => anyhow::bail!("não sei onde gravar o cache: HOME não está definido"),
    }
}

/// Deixa de ser root de vez e vira o usuário `uid` (grupo principal `gid`).
fn drop_to(uid: u32, gid: u32) -> std::io::Result<()> {
    // SAFETY: chamadas simples da libc. A ordem importa: grupos e gid antes do
    // uid, porque depois do setuid não há mais permissão para trocá-los.
    let ok = unsafe { libc::setgroups(1, &gid) == 0 && libc::setgid(gid) == 0 && libc::setuid(uid) == 0 };
    if ok { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// (pasta pessoal, grupo) de um usuário, pelo /etc/passwd
fn user_home(uid: u32) -> Option<(String, u32)> {
    // SAFETY: getpwuid devolve ponteiro para área estática; só a thread principal usa.
    unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() || (*pw).pw_dir.is_null() {
            return None;
        }
        Some((std::ffi::CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned(), (*pw).pw_gid))
    }
}

/// `--dump [LxA]`: desenha as quatro abas como texto (para conferência e testes).
fn dump(w: u16, h: u16) -> Result<()> {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::new();
    let mut term = Terminal::new(TestBackend::new(w, h))?;
    for tab in [Tab::Cpu, Tab::Gpu, Tab::Proc, Tab::Disco] {
        app.set_tab(tab);
        term.draw(|f| ui::view::draw(f, &mut app))?; // 1º desenho: calcula a área da tabela
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(1000));
            app.tick();
        }
        term.draw(|f| ui::view::draw(f, &mut app))?;
        let buf = term.backend().buffer();
        for y in 0..h {
            let line: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
            // saída fechada antes do fim (ex.: `aerotop --dump | head`): só para
            if writeln!(std::io::stdout(), "{}", line.trim_end()).is_err() {
                return Ok(());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
        |k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    fn eli(uid: u32) -> Option<(String, u32)> {
        (uid == 1000).then(|| ("/home/eli".to_string(), 1000))
    }

    #[test]
    fn parse_args_reconhece_as_opcoes() {
        let p = |v: &[&str]| parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(p(&[]), Ok(Cmd::Abrir));
        assert_eq!(p(&["--ram"]), Ok(Cmd::Ram));
        assert_eq!(p(&["--dump"]), Ok(Cmd::Dump(120, 40)));
        assert_eq!(p(&["--dump", "80x24"]), Ok(Cmd::Dump(80, 24)));
        assert_eq!(p(&["-V"]), Ok(Cmd::Versao));
        assert_eq!(p(&["--version"]), Ok(Cmd::Versao));
        assert_eq!(p(&["--dump", "--help"]), Ok(Cmd::Ajuda));
        assert_eq!(p(&["-h"]), Ok(Cmd::Ajuda));
        assert_eq!(p(&["--versao"]), Err("opção desconhecida: --versao".into()));
        assert_eq!(p(&["80x24"]), Err("opção desconhecida: 80x24".into()));
        for ruim in ["80", "0x24", "80x", "ax2", "9999x9999"] {
            assert_eq!(p(&["--dump", ruim]), Err(format!("tamanho inválido: {ruim} (exemplo: 120x40)")));
        }
    }

    #[test]
    fn espera_percebe_tecla_e_terminal_fechado() {
        let (mut a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let t = Instant::now();
        assert!(espera(b.as_raw_fd(), Duration::from_millis(30)));
        assert!(t.elapsed() >= Duration::from_millis(30));
        a.write_all(b"q").unwrap();
        let t = Instant::now();
        assert!(espera(b.as_raw_fd(), Duration::from_secs(5)));
        // e não só drop: um processo aberto por outro teste pode ter, por um
        // instante, uma cópia deste lado, e a conexão continuaria aberta
        a.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(!espera(b.as_raw_fd(), Duration::from_secs(5)));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn bg_osc_so_nos_terminais_que_voltam_a_cor() {
        let osc = Some(format!("\x1b]11;#{:06x}\x1b\\", ui::theme::BG_HEX));
        assert_eq!(bg_osc(env(&[("TERM", "xterm-kitty"), ("KITTY_WINDOW_ID", "1")])), osc);
        assert_eq!(bg_osc(env(&[("TERM", "xterm-256color"), ("TERM_PROGRAM", "WezTerm")])), osc);
        // terminal desconhecido: a cor poderia ficar trocada depois de sair
        assert_eq!(bg_osc(env(&[("TERM", "xterm-256color")])), None);
        assert_eq!(bg_osc(env(&[])), None);
        // kitty, mas dentro do tmux (as variáveis do kitty passam para dentro)
        assert_eq!(bg_osc(env(&[("TERM", "tmux-256color"), ("KITTY_WINDOW_ID", "1"), ("TMUX", "/tmp/tmux-1000/default,1,0")])), None);
        assert_eq!(bg_osc(env(&[("TERM", "screen"), ("KITTY_WINDOW_ID", "1")])), None);
    }

    #[test]
    fn cache_dest_como_root_vai_para_quem_chamou() {
        let vars = [("PKEXEC_UID", "1000"), ("HOME", "/root")];
        assert_eq!(cache_dest(true, env(&vars), eli).unwrap(), CacheDest::Caller { uid: 1000, gid: 1000, home: "/home/eli".into() });
        let sudo = [("SUDO_UID", "1000"), ("HOME", "/home/eli")];
        assert_eq!(cache_dest(true, env(&sudo), eli).unwrap(), CacheDest::Caller { uid: 1000, gid: 1000, home: "/home/eli".into() });
    }

    #[test]
    fn cache_dest_nao_grava_como_root_se_nao_acha_o_usuario() {
        // antes caía no $HOME ainda como root (com sudo, a pasta do próprio usuário)
        let vars = [("SUDO_UID", "1234"), ("HOME", "/home/eli")];
        let err = cache_dest(true, env(&vars), eli).unwrap_err();
        assert_eq!(err.to_string(), "não achei a pasta pessoal do usuário 1234");
    }

    #[test]
    fn cache_dest_sem_root_usa_o_home_e_ignora_as_variaveis_do_sudo() {
        let vars = [("SUDO_UID", "1234"), ("HOME", "/home/eli")];
        assert_eq!(cache_dest(false, env(&vars), eli).unwrap(), CacheDest::Me { home: "/home/eli".into() });
        // root de verdade, sem pkexec/sudo
        assert_eq!(cache_dest(true, env(&[("HOME", "/root")]), eli).unwrap(), CacheDest::Me { home: "/root".into() });
    }

    #[test]
    fn cache_dest_sem_home_da_erro_em_vez_de_gravar_na_raiz() {
        assert!(cache_dest(false, env(&[]), eli).is_err());
        assert!(cache_dest(false, env(&[("HOME", "")]), eli).is_err());
    }

    #[test]
    fn find_dmidecode_acha_nos_caminhos_padrao_e_no_path() {
        use std::ffi::OsStr;
        use std::path::{Path, PathBuf};

        assert_eq!(find_dmidecode(None, |p| p == Path::new("/usr/sbin/dmidecode")), Some(PathBuf::from("/usr/sbin/dmidecode")));
        assert_eq!(
            find_dmidecode(Some(OsStr::new("/usr/local/sbin:/opt/bin")), |p| p == Path::new("/opt/bin/dmidecode")),
            Some(PathBuf::from("/opt/bin/dmidecode"))
        );
        assert_eq!(find_dmidecode(Some(OsStr::new("/usr/bin:/bin")), |_| false), None);
    }

    #[test]
    fn ram_exec_error_mostra_stderr_no_codigo_127_do_pkexec() {
        use std::path::Path;
        let dmi = Path::new("/usr/sbin/dmidecode");

        assert_eq!(ram_exec_error(false, dmi, Some(126), "Request dismissed\n"), "Não consegui ler: a senha foi cancelada.");
        assert_eq!(
            ram_exec_error(false, dmi, Some(127), "No authentication agent found.\n"),
            "Não consegui ler: a senha foi recusada ou o pkexec falhou: No authentication agent found."
        );
        assert_eq!(ram_exec_error(false, dmi, Some(127), ""), "Não consegui ler: a senha foi recusada.");
        assert_eq!(
            ram_exec_error(true, dmi, Some(127), "No such file or directory\n"),
            "Não consegui ler a memória com o /usr/sbin/dmidecode: No such file or directory"
        );
        assert_eq!(ram_exec_error(true, dmi, Some(1), ""), "Não consegui ler a memória com o /usr/sbin/dmidecode (código 1).");
    }
}
