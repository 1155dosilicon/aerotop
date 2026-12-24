//! GPU amdgpu: uso pelos contadores de tempo do DRM fdinfo (contagem exata,
//! não amostragem — gpu_busy_percent nessa placa pulsa e dá número aleatório).
//! Quando há processos que não dá para ler (o Xorg do root), a média de várias
//! leituras do gpu_busy_percent completa a conta.
use super::procs::parse_stat;
use crate::util::{read_int, read_into, read_word};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const RESCAN_TICKS: u32 = 5;
const SEM_GPU: &str = "GPU AMD (amdgpu) não encontrada";

#[derive(Default, Clone)]
pub struct Sensors {
    pub temp: Option<i64>,
    pub sclk: Option<i64>,
    pub mclk: Option<i64>,
    pub fan: Option<i64>,
    pub power: Option<i64>,
    pub cap: Option<i64>,
    pub vram_used: Option<i64>,
    pub vram_total: Option<i64>,
    /// memória do PC emprestada à placa, em bytes
    pub gtt_used: Option<i64>,
    pub gtt_total: Option<i64>,
    /// tensão do chip, em mV
    pub volt: Option<i64>,
    /// link PCIe de agora (cai quando a placa está ociosa): "8 GT/s" e pistas
    pub pcie_speed: Option<String>,
    pub pcie_width: Option<i64>,
    /// power_dpm_force_performance_level: "auto", "low", "high", "manual"…
    pub level: Option<String>,
    /// saídas com monitor ligado: "DP-1", "HDMI-A-1"
    pub outputs: Vec<String>,
}

impl Sensors {
    /// Quanto da VRAM está em uso, em %.
    pub fn vram_pct(&self) -> Option<f64> {
        let (u, t) = (self.vram_used?, self.vram_total.filter(|t| *t > 0)?);
        Some(100.0 * u as f64 / t as f64)
    }
}

/// Uso da placa por um processo.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuProc {
    /// % do tempo da placa (gfx + compute); `None` até haver duas leituras
    pub pct: Option<f64>,
    /// bytes de VRAM
    pub vram: Option<u64>,
}

pub struct Gpu {
    /// `None` quando não há placa com o driver amdgpu
    dev: Option<Dev>,
    pub name: String,
    pub sens: Sensors,
    /// uso do decodificador e do codificador de vídeo, em %. `None` se nenhum
    /// processo legível os usou (o driver só os lista depois do primeiro uso)
    pub dec: Option<f64>,
    pub enc: Option<f64>,
    /// uso por PID, só dos processos que dá para ler e têm a placa aberta
    pub by_pid: HashMap<i32, GpuProc>,
    pub vbios: Option<String>,
}

/// O que o fdinfo conta de um cliente (uma abertura da placa).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Client {
    /// ns de gfx + compute
    ns: u64,
    dec: Option<u64>,
    enc: Option<u64>,
    vram: Option<u64>,
}

/// A placa encontrada e o estado da medição de uso.
struct Dev {
    /// /sys/class/drm/cardN/device
    dir: String,
    hwmon: Option<String>,
    /// endereço PCI (0000:01:00.0), para filtrar o fdinfo
    pdev: String,
    /// (PID, /proc/PID/fdinfo/N) de cada fd aberto na placa
    paths: Vec<(i32, String)>,
    /// (PID, cliente) da última leitura
    owners: Vec<(i32, u64)>,
    prev: Option<HashMap<u64, Client>>,
    spare: HashMap<u64, Client>,
    /// há processos cujos arquivos abertos não dá para ver
    hidden: bool,
    /// ligado só enquanto há processos ilegíveis
    busy: Option<BusyMeter>,
    /// pasta /sys/class/drm/cardN, onde ficam as saídas de vídeo
    card: String,
    prev_t: Instant,
    tick: u32,
    buf: String,
}

fn sorted_dir(dir: &str, prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(prefix))
        .collect();
    v.sort();
    v
}

/// Nome bonito a partir da saída de `lspci -mm -s <pdev>`.
fn lspci_name(txt: &str) -> Option<String> {
    // campos entre aspas: classe, fabricante, dispositivo, ...
    let dev = txt.split('"').skip(1).step_by(2).nth(2)?;
    let code = dev.split('[').next().unwrap_or("").trim();
    let (Some(a), Some(b)) = (dev.find('['), dev.rfind(']')) else { return Some(format!("AMD {dev}")) };
    if b < a {
        return Some(format!("AMD {dev}"));
    }
    // Um mesmo chip sai em várias placas ("RX 7600/… / PRO W7600"). Mostra todas:
    // escolher uma parte daria o nome de outro modelo a parte dos donos.
    let name = &dev[a + 1..b];
    let name = if name.starts_with("Radeon") { name.to_string() } else { format!("Radeon {name}") };
    Some(if code.is_empty() { format!("AMD {name}") } else { format!("AMD {name}  ({code})") })
}

/// "136 KiB" → bytes (sem unidade, já são bytes)
fn kib(v: &str) -> Option<u64> {
    let mut it = v.split_ascii_whitespace();
    let n: u64 = it.next()?.parse().ok()?;
    let mul = match it.next() {
        None => 1,
        Some("KiB") => 1 << 10,
        Some("MiB") => 1 << 20,
        Some("GiB") => 1 << 30,
        Some(_) => return None,
    };
    n.checked_mul(mul)
}

/// Um arquivo fdinfo de DRM: `Some((client-id, uso))` se for um cliente amdgpu
/// da placa `pdev` (vazio = qualquer placa).
fn parse_fdinfo(txt: &str, pdev: &str) -> Option<(u64, Client)> {
    let (mut drv, mut pd_ok, mut cid, mut c) = (false, true, None, Client::default());
    let mut residente = None;
    for line in txt.lines() {
        let Some((key, v)) = line.strip_prefix("drm-").and_then(|r| r.split_once(':')) else { continue };
        let ns = || v.split_ascii_whitespace().next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
        match key {
            "driver" => drv = v.trim() == "amdgpu",
            "pdev" => pd_ok = pdev.is_empty() || v.trim().is_empty() || v.trim() == pdev,
            "client-id" => cid = v.trim().parse().ok(),
            "engine-gfx" | "engine-compute" => c.ns += ns(),
            "engine-dec" => c.dec = Some(ns()),
            // placas novas têm mais de um codificador (enc, enc_1)
            k if k.starts_with("engine-enc") => c.enc = Some(c.enc.unwrap_or(0) + ns()),
            "memory-vram" => c.vram = kib(v),
            "resident-vram" => residente = kib(v),
            _ => {}
        }
    }
    // o nome antigo (memory-vram) pode sumir em kernels futuros
    c.vram = c.vram.or(residente);
    if drv && pd_ok { cid.map(|id| (id, c)) } else { None }
}

/// Tempo de GPU gasto entre duas leituras, só de clientes que já existiam
/// (cliente novo só vira base para a próxima).
fn busy_ns(prev: &HashMap<u64, Client>, cur: &HashMap<u64, Client>) -> u64 {
    cur.iter().filter_map(|(cid, c)| c.ns.checked_sub(prev.get(cid)?.ns)).sum()
}

/// Como [`busy_ns`], para um motor que pode nem aparecer. `None` se ninguém o usou.
fn engine_ns(prev: &HashMap<u64, Client>, cur: &HashMap<u64, Client>, f: fn(&Client) -> Option<u64>) -> Option<u64> {
    let gasto = |(cid, c): (&u64, &Client)| {
        // o cliente já existia sem o motor: usou pela primeira vez agora
        let antes = prev.get(cid).map(|p| f(p).unwrap_or(0));
        Some(f(c)?.saturating_sub(antes.unwrap_or(u64::MAX)))
    };
    cur.iter().filter_map(gasto).reduce(|a, b| a + b)
}

/// Soma o uso por processo. `dt_ns` é o tempo entre as leituras.
fn per_pid(
    owners: &[(i32, u64)],
    prev: Option<&HashMap<u64, Client>>,
    cur: &HashMap<u64, Client>,
    dt_ns: f64,
    out: &mut HashMap<i32, GpuProc>,
) {
    out.clear();
    for (pid, cid) in owners {
        let Some(c) = cur.get(cid) else { continue };
        let g = out.entry(*pid).or_default();
        if let Some(d) = prev.and_then(|p| c.ns.checked_sub(p.get(cid)?.ns)).filter(|_| dt_ns > 0.0) {
            g.pct = Some((g.pct.unwrap_or(0.0) + 100.0 * d as f64 / dt_ns).min(100.0));
        }
        if let Some(v) = c.vram {
            g.vram = Some(g.vram.unwrap_or(0) + v);
        }
    }
}

/// Média do gpu_busy_percent, lido várias vezes por segundo numa thread: uma
/// leitura só cai ora em 0, ora num pico. A thread acaba quando ele é solto.
struct BusyMeter {
    /// soma das leituras nos 32 bits de cima, quantas foram nos de baixo
    acc: Arc<AtomicU64>,
}

const BUSY_EVERY: Duration = Duration::from_millis(70);

impl BusyMeter {
    /// `None` se a placa não tem esse arquivo.
    fn start(dir: &str) -> Option<BusyMeter> {
        let f = std::fs::File::open(format!("{dir}/gpu_busy_percent")).ok()?;
        let acc = Arc::new(AtomicU64::new(0));
        let fraco = Arc::downgrade(&acc);
        let laco = move || {
            loop {
                std::thread::sleep(BUSY_EVERY);
                let Some(acc) = fraco.upgrade() else { return };
                let mut b = [0u8; 8];
                // falha passageira (placa reiniciando ou dormindo): fica sem a leitura
                let v = f.read_at(&mut b, 0).ok().and_then(|n| std::str::from_utf8(&b[..n]).ok()?.trim().parse::<u64>().ok());
                if let Some(v) = v {
                    acc.fetch_add(v.min(100) << 32 | 1, Ordering::Relaxed);
                }
            }
        };
        std::thread::Builder::new().name("gpu-busy".into()).stack_size(64 << 10).spawn(laco).ok()?;
        Some(BusyMeter { acc })
    }

    /// Média desde a última chamada.
    fn take(&self) -> Option<f64> {
        let v = self.acc.swap(0, Ordering::Relaxed);
        let (soma, n) = (v >> 32, v & 0xffff_ffff);
        (n > 0).then_some(soma as f64 / n as f64)
    }
}

/// "8.0 GT/s PCIe" → "8 GT/s"; `None` para "Unknown".
fn pcie_speed(v: &str) -> Option<String> {
    let mut it = v.split_ascii_whitespace();
    let (n, un) = (it.next()?, it.next()?);
    n.parse::<f64>().ok()?;
    Some(format!("{} {un}", n.strip_suffix(".0").unwrap_or(n).replace('.', ",")))
}

impl Gpu {
    pub fn new() -> Self {
        let dev = Dev::find();
        let name = dev
            .as_ref()
            .map(|d| {
                let out = std::process::Command::new("lspci").args(["-mm", "-s", &d.pdev]).output();
                out.ok().and_then(|o| lspci_name(&String::from_utf8_lossy(&o.stdout))).unwrap_or_else(|| "GPU AMD".into())
            })
            .unwrap_or_else(|| SEM_GPU.into());
        let vbios = dev.as_ref().and_then(|d| read_word(&format!("{}/vbios_version", d.dir), &mut String::new()));
        Gpu { dev, name, sens: Sensors::default(), dec: None, enc: None, by_pid: HashMap::new(), vbios }
    }

    /// PC sem placa AMD, para os testes da tela.
    #[cfg(test)]
    pub fn sem_placa() -> Self {
        Gpu { dev: None, name: SEM_GPU.into(), sens: Sensors::default(), dec: None, enc: None, by_pid: HashMap::new(), vbios: None }
    }

    /// Placa inventada, sem nada para ler, para os testes da tela.
    #[cfg(test)]
    pub fn falsa(sens: Sensors) -> Self {
        let dev = Dev::nova("/nao/existe".into(), "/nao/existe/device".into(), "0000:01:00.0".into(), None);
        Gpu { dev: Some(dev), name: "AMD Radeon RX 7600/7600 XT / PRO W7600  (Navi 33)".into(), sens, ..Gpu::sem_placa() }
    }

    /// Endereço PCI da placa ("0000:01:00.0").
    pub fn pdev(&self) -> Option<&str> {
        self.dev.as_ref().map(|d| d.pdev.as_str()).filter(|p| !p.is_empty())
    }

    /// O uso só conta os processos deste usuário? (Há outros ilegíveis e a placa
    /// não tem o gpu_busy_percent para completar.)
    pub fn only_mine(&self) -> bool {
        self.dev.as_ref().is_some_and(|d| d.hidden && d.busy.is_none())
    }

    pub fn ok(&self) -> bool {
        self.dev.is_some()
    }

    /// Uso da GPU (0–100) desde a última chamada. `None` na primeira vez.
    pub fn sample(&mut self) -> Option<f64> {
        let d = self.dev.as_mut()?;
        if d.tick.is_multiple_of(RESCAN_TICKS) {
            d.rescan();
        }
        d.tick = d.tick.wrapping_add(1);

        let mut cur = std::mem::take(&mut d.spare);
        cur.clear();
        d.read_clients(&mut cur);
        let now = Instant::now();
        let dt = now.duration_since(d.prev_t).as_nanos() as f64;
        d.prev_t = now;
        let prev = d.prev.as_ref().filter(|_| dt > 0.0);
        let pct = |ns: u64| (100.0 * ns as f64 / dt).min(100.0);
        // o que os processos ilegíveis gastam só aparece no uso geral da placa
        let geral = d.busy.as_ref().and_then(BusyMeter::take).unwrap_or(0.0);
        let result = prev.map(|p| pct(busy_ns(p, &cur)).max(geral));
        self.dec = prev.and_then(|p| engine_ns(p, &cur, |c| c.dec)).map(pct);
        self.enc = prev.and_then(|p| engine_ns(p, &cur, |c| c.enc)).map(pct);
        per_pid(&d.owners, prev, &cur, dt, &mut self.by_pid);
        // o mapa antigo vira o "reserva" da próxima leitura (sem alocar de novo)
        d.spare = d.prev.replace(cur).unwrap_or_default();
        result
    }

    /// Lê os sensores. `all` = todos; senão só VRAM (para o histórico) e,
    /// se `temp`, a temperatura.
    pub fn read_sensors(&mut self, all: bool, temp: bool) {
        let Some(d) = &mut self.dev else { return };
        let s = &mut self.sens;
        let b = &mut d.buf;
        let dir = &d.dir;
        s.vram_used = read_int(&format!("{dir}/mem_info_vram_used"), b);
        s.vram_total = read_int(&format!("{dir}/mem_info_vram_total"), b);
        if all {
            s.gtt_used = read_int(&format!("{dir}/mem_info_gtt_used"), b);
            s.gtt_total = read_int(&format!("{dir}/mem_info_gtt_total"), b);
            s.pcie_speed = read_word(&format!("{dir}/current_link_speed"), b).and_then(|v| pcie_speed(&v));
            s.pcie_width = read_int(&format!("{dir}/current_link_width"), b).filter(|v| *v > 0);
            s.level = read_word(&format!("{dir}/power_dpm_force_performance_level"), b);
            // `status` devolve o que o kernel já sabe, sem sondar o monitor
            let saidas = sorted_dir(&d.card, "card").into_iter();
            s.outputs = saidas
                .filter(|o| read_into(&format!("{}/{o}/status", d.card), b) && b.trim() == "connected")
                .filter_map(|o| Some(o.split_once('-')?.1.to_string()))
                .collect();
        }
        let Some(h) = &d.hwmon else { return };
        if all || temp {
            s.temp = read_int(&format!("{h}/temp1_input"), b);
        }
        if all {
            s.sclk = read_int(&format!("{h}/freq1_input"), b);
            s.mclk = read_int(&format!("{h}/freq2_input"), b);
            s.fan = read_int(&format!("{h}/fan1_input"), b);
            s.power = read_int(&format!("{h}/power1_input"), b).filter(|v| *v != 0).or_else(|| read_int(&format!("{h}/power1_average"), b));
            s.cap = read_int(&format!("{h}/power1_cap"), b);
            s.volt = read_int(&format!("{h}/in0_input"), b);
        }
    }
}

impl Dev {
    /// Primeira placa /sys/class/drm/cardN com o driver amdgpu.
    fn find() -> Option<Dev> {
        let mut buf = String::new();
        for card in sorted_dir("/sys/class/drm", "card") {
            if card.contains('-') || !card[4..].starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            let dir = format!("/sys/class/drm/{card}/device");
            read_into(&format!("{dir}/uevent"), &mut buf);
            if !buf.lines().any(|l| l == "DRIVER=amdgpu") {
                continue;
            }
            let pdev =
                std::fs::canonicalize(&dir).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
            let hwmon = sorted_dir(&format!("{dir}/hwmon"), "hwmon").first().map(|h| format!("{dir}/hwmon/{h}"));
            return Some(Dev::nova(format!("/sys/class/drm/{card}"), dir, pdev, hwmon));
        }
        None
    }

    fn nova(card: String, dir: String, pdev: String, hwmon: Option<String>) -> Dev {
        Dev {
            card,
            dir,
            hwmon,
            pdev,
            paths: Vec::new(),
            owners: Vec::new(),
            hidden: false,
            busy: None,
            prev: None,
            spare: HashMap::new(),
            prev_t: Instant::now(),
            tick: 0,
            buf: String::new(),
        }
    }

    fn read_clients(&mut self, out: &mut HashMap<u64, Client>) {
        let buf = &mut self.buf;
        let pdev = &self.pdev;
        let owners = &mut self.owners;
        owners.clear();
        self.paths.retain(|(pid, path)| {
            if !read_into(path, buf) {
                return false; // fd fechado / processo saiu
            }
            if let Some((cid, c)) = parse_fdinfo(buf, pdev) {
                // fds duplicados do mesmo cliente: conta uma vez
                let e = out.entry(cid).or_insert(c);
                if c.ns > e.ns {
                    *e = c;
                }
                if !owners.contains(&(*pid, cid)) {
                    owners.push((*pid, cid));
                }
            }
            true
        });
    }

    fn rescan(&mut self) {
        self.paths.clear();
        self.hidden = false;
        let Ok(rd) = std::fs::read_dir("/proc") else { return };
        let mut p = String::new();
        for e in rd.flatten() {
            let name = e.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
            p.clear();
            let _ = write!(p, "/proc/{pid}/fd");
            let fds = match std::fs::read_dir(&p) {
                Ok(fds) => fds,
                Err(e) => {
                    // threads do kernel também negam, mas não usam a placa por aqui
                    if !self.hidden && e.kind() == std::io::ErrorKind::PermissionDenied {
                        p.clear();
                        let _ = write!(p, "/proc/{pid}/stat");
                        self.hidden = read_into(&p, &mut self.buf) && parse_stat(&self.buf).is_some_and(|s| !s.kthread);
                    }
                    continue;
                }
            };
            for fd in fds.flatten() {
                if let Ok(target) = std::fs::read_link(fd.path())
                    && target.as_os_str().as_encoded_bytes().starts_with(b"/dev/dri/")
                    && let Some(fdn) = fd.file_name().to_str()
                {
                    self.paths.push((pid, format!("/proc/{pid}/fdinfo/{fdn}")));
                }
            }
        }
        if !self.hidden {
            self.busy = None; // a thread percebe e acaba
        } else if self.busy.is_none() {
            self.busy = BusyMeter::start(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lspci_name_monta_o_nome_radeon() {
        let txt = r#"01:00.0 "VGA compatible controller" "Advanced Micro Devices, Inc. [AMD/ATI]" "Lexa PRO [Radeon 540/540X/550/550X / RX 540X/550/550X]" -rc7 "ASUSTeK""#;
        assert_eq!(lspci_name(txt).unwrap(), "AMD Radeon 540/540X/550/550X / RX 540X/550/550X  (Lexa PRO)");
        // quem tem uma RX 7600 não pode ver o nome da PRO W7600
        let rx = r#"03:00.0 "VGA" "AMD" "Navi 33 [Radeon RX 7600/7600 XT/7600M XT/7600S/7700S / PRO W7600]""#;
        assert_eq!(lspci_name(rx).unwrap(), "AMD Radeon RX 7600/7600 XT/7600M XT/7600S/7700S / PRO W7600  (Navi 33)");
        let sem_colchetes = r#"01:00.0 "VGA" "AMD" "Navi 23""#;
        assert_eq!(lspci_name(sem_colchetes).unwrap(), "AMD Navi 23");
        assert_eq!(lspci_name(""), None);
    }

    const FDINFO: &str = "pos:\t0\nflags:\t02100002\ndrm-driver:\tamdgpu\ndrm-client-id:\t17\n\
                          drm-pdev:\t0000:01:00.0\ndrm-engine-gfx:\t1500 ns\ndrm-engine-compute:\t500 ns\n\
                          drm-engine-dma:\t9999 ns\n";

    fn cl(ns: u64) -> Client {
        Client { ns, ..Client::default() }
    }

    #[test]
    fn parse_fdinfo_soma_gfx_e_compute() {
        assert_eq!(parse_fdinfo(FDINFO, "0000:01:00.0"), Some((17, cl(2000))));
        assert_eq!(parse_fdinfo(FDINFO, ""), Some((17, cl(2000))));
    }

    #[test]
    fn parse_fdinfo_le_vram_e_motores_de_video() {
        let txt = format!(
            "{FDINFO}drm-resident-vram:\t2 MiB\ndrm-memory-vram:\t136 KiB\ndrm-engine-dec:\t7 ns\ndrm-engine-enc:\t1 ns\ndrm-engine-enc_1:\t2 ns\n"
        );
        let (_, c) = parse_fdinfo(&txt, "").unwrap();
        assert_eq!(c, Client { ns: 2000, dec: Some(7), enc: Some(3), vram: Some(136 << 10) });
        let (_, c) = parse_fdinfo(&txt.replace("memory-vram", "outra"), "").unwrap();
        assert_eq!(c.vram, Some(2 << 20));
    }

    #[test]
    fn parse_fdinfo_ignora_outra_placa_e_outro_driver() {
        assert_eq!(parse_fdinfo(FDINFO, "0000:02:00.0"), None);
        assert_eq!(parse_fdinfo(&FDINFO.replace("amdgpu", "i915"), ""), None);
        assert_eq!(parse_fdinfo("pos:\t0\n", ""), None);
    }

    #[test]
    fn busy_ns_ignora_cliente_novo_e_contador_que_voltou() {
        let prev = HashMap::from([(1, cl(1000)), (2, cl(5000))]);
        let cur = HashMap::from([(1, cl(1600)), (2, cl(4000)), (3, cl(9000))]);
        assert_eq!(busy_ns(&prev, &cur), 600);
    }

    #[test]
    fn motor_de_video_sem_uso_fica_sem_valor() {
        let dec = |d| Client { dec: d, ..Client::default() };
        let f: fn(&Client) -> Option<u64> = |c| c.dec;
        let prev = HashMap::from([(1, dec(None)), (2, dec(Some(50)))]);
        assert_eq!(engine_ns(&prev, &HashMap::from([(1, dec(None))]), f), None);
        // o cliente 1 usou pela primeira vez, o 3 acabou de aparecer
        let cur = HashMap::from([(1, dec(Some(30))), (2, dec(Some(60))), (3, dec(Some(999)))]);
        assert_eq!(engine_ns(&prev, &cur, f), Some(40));
    }

    #[test]
    fn uso_por_processo_soma_os_clientes_dele() {
        let v = |ns, vram| Client { ns, vram, ..Client::default() };
        let prev = HashMap::from([(1, v(0, None)), (2, v(100, None))]);
        let cur = HashMap::from([(1, v(100, Some(10))), (2, v(300, Some(5))), (3, v(900, None))]);
        let mut out = HashMap::new();
        per_pid(&[(7, 1), (7, 2), (8, 3)], Some(&prev), &cur, 1000.0, &mut out);
        assert_eq!(out[&7], GpuProc { pct: Some(30.0), vram: Some(15) });
        // cliente novo: ainda não dá para dizer
        assert_eq!(out[&8], GpuProc { pct: None, vram: None });
    }

    #[test]
    fn media_do_uso_geral() {
        let m = BusyMeter { acc: Arc::new(AtomicU64::new(0)) };
        assert_eq!(m.take(), None);
        for v in [0u64, 100, 50] {
            m.acc.fetch_add(v << 32 | 1, Ordering::Relaxed);
        }
        assert_eq!(m.take(), Some(50.0));
        assert_eq!(m.take(), None);
    }

    #[test]
    fn velocidade_do_pcie() {
        assert_eq!(pcie_speed("8.0 GT/s PCIe").as_deref(), Some("8 GT/s"));
        assert_eq!(pcie_speed("2.5 GT/s PCIe").as_deref(), Some("2,5 GT/s"));
        assert_eq!(pcie_speed("Unknown"), None);
    }
}
