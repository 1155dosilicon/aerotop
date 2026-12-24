//! CPU, memória, zram, pressão e contagens — lidos direto de /proc e /sys.
//! Rede e disco ficam em `net.rs` e `disk.rs`.
use crate::util::{read_int, read_into, read_word, round1};
use std::collections::{HashMap, HashSet};

// ───────────────────────────── CPU ─────────────────────────────
#[derive(Default)]
pub struct Cpu {
    prev: Vec<(u64, u64)>, // (ocupado, total) por núcleo
    pub per: Vec<f64>,
    /// número de cada CPU lógica de `per` (as desligadas não aparecem no /proc/stat)
    pub ids: Vec<usize>,
    pub total: f64,
    buf: String,
}

impl Cpu {
    pub fn sample(&mut self) {
        let mut buf = std::mem::take(&mut self.buf);
        if read_into("/proc/stat", &mut buf) {
            self.update(&buf);
        }
        self.buf = buf;
    }

    /// Atualiza o uso por núcleo com um novo conteúdo de /proc/stat.
    fn update(&mut self, stat: &str) {
        let mut i = 0;
        for line in stat.lines() {
            let Some(rest) = line.strip_prefix("cpu") else { break };
            if !rest.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                continue; // linha "cpu " agregada
            }
            let mut toks = rest.split_ascii_whitespace();
            let id: usize = toks.next().and_then(|v| v.parse().ok()).unwrap_or(i);
            let mut f = [0u64; 8];
            for (k, tok) in toks.take(8).enumerate() {
                f[k] = tok.parse().unwrap_or(0);
            }
            let total: u64 = f.iter().sum();
            let busy = total - f[3] - f[4]; // tira idle e iowait
            if i >= self.prev.len() {
                self.prev.push((busy, total));
                self.per.push(0.0);
                self.ids.push(id);
            } else {
                self.ids[i] = id;
                let (pb, pt) = self.prev[i];
                let dt = total.saturating_sub(pt);
                self.per[i] = if dt == 0 { 0.0 } else { round1((100.0 * busy.saturating_sub(pb) as f64 / dt as f64).clamp(0.0, 100.0)) };
                self.prev[i] = (busy, total);
            }
            i += 1;
        }
        self.prev.truncate(i);
        self.per.truncate(i);
        self.ids.truncate(i);
        self.total = if self.per.is_empty() { 0.0 } else { self.per.iter().sum::<f64>() / self.per.len() as f64 };
    }
}

// ───────────────────────────── carga média e tempo ligado ─────────────────────────────
/// Carga média (/proc/loadavg) e tempo desde o boot (/proc/uptime).
#[derive(Default)]
pub struct Load {
    /// médias de 1, 5 e 15 minutos
    pub avg: Option<[f64; 3]>,
    /// total de threads (0 = não deu para ler)
    pub threads: u32,
    /// segundos desde o boot
    pub uptime: Option<u64>,
    buf: String,
}

impl Load {
    pub fn sample(&mut self) {
        let mut buf = std::mem::take(&mut self.buf);
        if read_into("/proc/loadavg", &mut buf) {
            self.update(&buf);
        }
        if read_into("/proc/uptime", &mut buf) {
            self.uptime = uptime_secs(&buf);
        }
        self.buf = buf;
    }

    /// "0.52 0.61 0.70 2/1234 5678"
    fn update(&mut self, loadavg: &str) {
        let mut toks = loadavg.split_ascii_whitespace();
        let mut avg = [0.0; 3];
        for slot in &mut avg {
            let Some(v) = toks.next().and_then(|t| t.parse().ok()) else {
                self.avg = None;
                return;
            };
            *slot = v;
        }
        self.avg = Some(avg);
        let (_, t) = toks.next().and_then(|t| t.split_once('/')).unwrap_or_default();
        self.threads = t.parse().unwrap_or(0);
    }
}

/// "12345.67 98765.43" → 12345 (o 1º campo é o tempo ligado; o 2º, ocioso somado de todas as CPUs).
fn uptime_secs(txt: &str) -> Option<u64> {
    let s: f64 = txt.split_ascii_whitespace().next()?.parse().ok()?;
    (s.is_finite() && s >= 0.0).then_some(s as u64)
}

// ───────────────────────────── temperatura da CPU ─────────────────────────────
/// Sensor de temperatura da CPU, achado no /sys/class/hwmon:
/// `coretemp` (Intel, com pacote e núcleos), `k10temp`/`zenpower` (AMD),
/// `cpu_thermal` (ARM) ou, por último, a thermal zone `x86_pkg_temp`.
#[derive(Default)]
pub struct CpuTemp {
    pkg_paths: Vec<String>,
    core_paths: Vec<String>,
    /// por número de CPU lógica: índice em `core_paths`
    cpu_core: Vec<Option<usize>>,
    /// limite "quente" do sensor, em m°C (temp*_max), se houver
    pub high: Option<i64>,
    /// temperatura do pacote (a maior, se houver mais de um soquete), em m°C
    pub pkg: Option<i64>,
    core_vals: Vec<Option<i64>>,
    buf: String,
}

impl CpuTemp {
    pub fn new() -> Self {
        let mut t = CpuTemp::default();
        let mut hw: Vec<(String, String)> = std::fs::read_dir("/sys/class/hwmon")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let p = e.path().to_string_lossy().into_owned();
                let name = std::fs::read_to_string(format!("{p}/name")).ok()?;
                Some((name.trim().to_string(), p))
            })
            .collect();
        hw.sort_by(|a, b| a.1.cmp(&b.1));

        // Intel coretemp: um hwmon por soquete, com "Package id N" e "Core K"
        let mut cores: HashMap<(i64, i64), usize> = HashMap::new();
        for (_, h) in hw.iter().filter(|(n, _)| n == "coretemp") {
            let mut pkg_id = None;
            let mut local: Vec<(i64, String)> = Vec::new();
            for (label, input) in temp_inputs(h) {
                if let Some(v) = label.strip_prefix("Package id ") {
                    pkg_id = v.trim().parse().ok();
                    t.pkg_paths.push(input.clone());
                    t.read_high(&input);
                } else if let Some(v) = label.strip_prefix("Core ")
                    && let Ok(k) = v.trim().parse()
                {
                    local.push((k, input));
                }
            }
            for (k, input) in local {
                cores.insert((pkg_id.unwrap_or(0), k), t.core_paths.len());
                t.core_paths.push(input);
            }
        }
        if !cores.is_empty() {
            let mut b = String::new();
            for id in 0..1024usize {
                let base = format!("/sys/devices/system/cpu/cpu{id}/topology");
                let Some(core) = read_int(&format!("{base}/core_id"), &mut b) else {
                    if id > 0 && !std::path::Path::new(&format!("/sys/devices/system/cpu/cpu{id}")).exists() {
                        break;
                    }
                    t.cpu_core.push(None);
                    continue;
                };
                let pkg = read_int(&format!("{base}/physical_package_id"), &mut b).unwrap_or(0);
                t.cpu_core.push(cores.get(&(pkg, core)).copied());
            }
        }

        // AMD e outros: só a temperatura geral
        if t.pkg_paths.is_empty() {
            for want in ["k10temp", "zenpower", "cpu_thermal", "soc_thermal"] {
                let Some((_, h)) = hw.iter().find(|(n, _)| n == want) else { continue };
                let inputs = temp_inputs(h);
                // k10temp: Tdie é a real; Tctl pode ter deslocamento em alguns Ryzen
                let pick = ["Tdie", "Tctl"].iter().find_map(|l| inputs.iter().find(|(lab, _)| lab == l)).or_else(|| inputs.first());
                if let Some((_, input)) = pick {
                    t.pkg_paths.push(input.clone());
                    t.read_high(input);
                    break;
                }
            }
        }
        if t.pkg_paths.is_empty() {
            for e in std::fs::read_dir("/sys/class/thermal").into_iter().flatten().flatten() {
                let p = e.path().to_string_lossy().into_owned();
                let ty = std::fs::read_to_string(format!("{p}/type")).unwrap_or_default();
                if ty.trim() == "x86_pkg_temp" {
                    t.pkg_paths.push(format!("{p}/temp"));
                    break;
                }
            }
        }
        t.core_vals = vec![None; t.core_paths.len()];
        t.sample();
        t
    }

    fn read_high(&mut self, input: &str) {
        if self.high.is_none() {
            let max = input.replace("_input", "_max");
            self.high = read_int(&max, &mut self.buf).filter(|v| *v > 0);
        }
    }

    pub fn ok(&self) -> bool {
        !self.pkg_paths.is_empty() || !self.core_paths.is_empty()
    }

    pub fn sample(&mut self) {
        let b = &mut self.buf;
        for (v, p) in self.core_vals.iter_mut().zip(&self.core_paths) {
            *v = read_int(p, b);
        }
        self.pkg = self.pkg_paths.iter().filter_map(|p| read_int(p, b)).max();
        if self.pkg.is_none() {
            self.pkg = self.core_vals.iter().flatten().copied().max();
        }
    }

    /// temperatura do núcleo físico onde está a CPU lógica `id`, em m°C
    pub fn of_cpu(&self, id: usize) -> Option<i64> {
        self.cpu_core.get(id).copied().flatten().and_then(|k| self.core_vals[k])
    }
}

/// (rótulo, caminho do temp*_input) de um hwmon, em ordem numérica
fn temp_inputs(h: &str) -> Vec<(String, String)> {
    let mut v: Vec<(u32, String, String)> = std::fs::read_dir(h)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let f = e.file_name().into_string().ok()?;
            let n: u32 = f.strip_prefix("temp")?.strip_suffix("_input")?.parse().ok()?;
            let label = std::fs::read_to_string(format!("{h}/temp{n}_label")).unwrap_or_default();
            Some((n, label.trim().to_string(), format!("{h}/{f}")))
        })
        .collect();
    v.sort();
    v.into_iter().map(|(_, l, p)| (l, p)).collect()
}

pub fn cpu_name() -> String {
    let mut buf = String::new();
    read_into("/proc/cpuinfo", &mut buf);
    let name = buf
        .lines()
        .find(|l| l.starts_with("model name"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim())
        .unwrap_or("CPU desconhecida");
    name.replace("(R)", "").replace("(TM)", "").replace("  ", " ").trim().to_string()
}

// ───────────────────────────── memória ─────────────────────────────
#[derive(Default)]
pub struct Mem {
    pub total: u64,
    pub available: u64,
    pub used: u64,
    pub percent: f64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub comp: MemComp,
    buf: String,
}

/// Composição da memória, em bytes. `used` + `reclaim` + `free` = total: são
/// as três faixas da barra. (O "Cached" do kernel não serve para somar: inclui
/// a memória compartilhada, que já conta em `used`.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemComp {
    pub free: Option<u64>,
    /// cache que o kernel devolve quando alguém precisa
    pub reclaim: Option<u64>,
    pub shared: Option<u64>,
    /// ainda não gravada no disco
    pub dirty: Option<u64>,
    /// prometida aos programas (pode passar do total: nem tudo que se pede é usado)
    pub committed: Option<u64>,
}

impl Mem {
    pub fn sample(&mut self) {
        let mut buf = std::mem::take(&mut self.buf);
        if read_into("/proc/meminfo", &mut buf) {
            self.update(&buf);
        }
        self.buf = buf;
    }

    fn update(&mut self, meminfo: &str) {
        let (mut total, mut avail, mut st, mut sf) = (0u64, 0u64, 0u64, 0u64);
        let mut c = MemComp::default();
        for line in meminfo.lines() {
            let Some((key, rest)) = line.split_once(':') else { continue };
            let extra = match key {
                "MemFree" => Some(&mut c.free),
                "Shmem" => Some(&mut c.shared),
                "Dirty" => Some(&mut c.dirty),
                "Committed_AS" => Some(&mut c.committed),
                _ => None,
            };
            if let Some(slot) = extra {
                *slot = rest.split_ascii_whitespace().next().and_then(|v| v.parse::<u64>().ok()).map(|kb| kb * 1024);
                continue;
            }
            let slot = match key {
                "MemTotal" => &mut total,
                "MemAvailable" => &mut avail,
                "SwapTotal" => &mut st,
                "SwapFree" => &mut sf,
                _ => continue,
            };
            *slot = rest.split_ascii_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0) * 1024;
        }
        self.total = total;
        self.available = avail;
        // psutil 7: "used" = total - disponível
        self.used = total.saturating_sub(avail);
        self.percent = if total > 0 { round1(100.0 * self.used as f64 / total as f64) } else { 0.0 };
        // o disponível pode ficar abaixo do livre (reservas do kernel): limita
        // para as três faixas continuarem somando o total
        c.free = c.free.map(|f| f.min(avail));
        c.reclaim = c.free.map(|f| avail - f);
        self.comp = c;
        self.swap_total = st;
        self.swap_used = st.saturating_sub(sf);
    }
}

/// Resumo de uma linha para o `--ram`: "11891 MB  ·  DDR3 1333 MT/s  ·  4 pentes".
pub fn ram_info_from(home: &str, total_bytes: u64) -> String {
    ram_info_text(&ram_cache(home), total_bytes)
}

/// Os mesmos dados em partes, para a tela arrumar como quiser.
pub fn ram_sticks(total_bytes: u64) -> RamSticks {
    ram_parse(&ram_cache(&std::env::var("HOME").unwrap_or_default()), total_bytes)
}

fn ram_cache(home: &str) -> String {
    let mut txt = String::new();
    read_into(&format!("{home}/.cache/aerotop/dmidecode-memory.txt"), &mut txt);
    txt
}

/// O que o dmidecode contou sobre os pentes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RamSticks {
    /// "DDR3 1600 MT/s", "LPDDR5" ou "1600 MT/s", conforme o que se sabe
    pub kind: Option<String>,
    /// número de pentes (0 = não se sabe)
    pub count: u32,
    /// o que o usuário precisa fazer para ver (ou atualizar) os dados
    pub hint: Option<&'static str>,
}

const RAM_MARCA: &str = "# aerotop MemTotal:";

/// Primeira linha do cache: a RAM que o kernel via quando o `--ram` rodou.
pub fn ram_cache_header(total_bytes: u64) -> String {
    format!("{RAM_MARCA} {total_bytes}\n")
}

/// Resumo da RAM a partir da saída do `dmidecode -t memory` (pode ser vazia).
fn ram_info_text(txt: &str, total_bytes: u64) -> String {
    let r = ram_parse(txt, total_bytes);
    let mut parts = vec![format!("{} MB", total_bytes >> 20)];
    parts.extend(r.kind);
    parts.extend(r.hint.map(String::from));
    if r.count > 0 {
        parts.push(format!("{} pente{}", r.count, if r.count > 1 { "s" } else { "" }));
    }
    parts.join("  ·  ")
}

/// "1600 MT/s" ou "1600 MHz"; `None` para "Unknown" e afins.
fn ram_speed(v: &str) -> Option<String> {
    let v = v.trim_start();
    let nd = v.bytes().take_while(u8::is_ascii_digit).count();
    let unit = v[nd..].trim_start();
    let unit = ["MT/s", "MHz"].into_iter().find(|u| unit.starts_with(u))?;
    (nd > 0).then(|| format!("{} {}", &v[..nd], unit))
}

/// "4 GiB" → bytes. O dmidecode 3.7 passou a escrever GiB/MiB no lugar de GB/MB.
fn ram_size(v: &str) -> Option<u64> {
    let v = v.trim_start();
    let nd = v.bytes().take_while(u8::is_ascii_digit).count();
    let n: u64 = v[..nd].parse().ok().filter(|n| *n > 0)?;
    let mul = match v[nd..].split_ascii_whitespace().next()? {
        "MB" | "MiB" => 1 << 20,
        "GB" | "GiB" => 1 << 30,
        "TB" | "TiB" => 1 << 40,
        _ => return None,
    };
    n.checked_mul(mul)
}

fn ram_parse(txt: &str, total_bytes: u64) -> RamSticks {
    if txt.trim().is_empty() {
        return RamSticks { hint: Some("velocidade: rode  aerotop --ram"), ..RamSticks::default() };
    }
    let (mut tipo, mut conf, mut speed, mut count, mut soma, mut antes) = (None, None, None, 0, 0u64, None);
    for line in txt.lines() {
        let l = line.trim_start();
        if let Some(v) = l.strip_prefix(RAM_MARCA) {
            antes = v.trim().parse::<u64>().ok().filter(|n| *n > 0);
        } else if let Some(v) = l.strip_prefix("Type:") {
            let t = v.split_whitespace().next().unwrap_or("");
            // DDR4, LPDDR5…
            if tipo.is_none() && t.contains("DDR") {
                tipo = Some(t.to_string());
            }
        } else if let Some(v) = l.strip_prefix("Configured Memory Speed:") {
            conf = conf.or_else(|| ram_speed(v));
        } else if let Some(v) = l.strip_prefix("Speed:") {
            speed = speed.or_else(|| ram_speed(v));
        } else if let Some(n) = l.strip_prefix("Size:").and_then(ram_size) {
            count += 1;
            soma = soma.saturating_add(n);
        }
    }
    // O cache é de outra configuração de pentes (trocou, tirou ou pôs memória)?
    let mudou = match antes {
        // compara com o que o kernel via na época (varia um pouco entre versões
        // do kernel): não importa quanto o firmware ou o vídeo reservam
        Some(a) => a.abs_diff(total_bytes).saturating_mul(100) > a.saturating_mul(4),
        // cache antigo, sem a marca: o kernel nunca vê mais que o instalado, mas
        // pode ver bem menos (o vídeo integrado chega a reservar vários GB)
        None => count > 0 && (soma < total_bytes || total_bytes < soma / 2),
    };
    if mudou {
        return RamSticks { hint: Some("pentes mudaram: rode  aerotop --ram"), ..RamSticks::default() };
    }
    let kind: Vec<String> = [tipo, conf.or(speed)].into_iter().flatten().collect();
    RamSticks { kind: (!kind.is_empty()).then(|| kind.join(" ")), count, hint: None }
}

// ───────────────────────────── zram ─────────────────────────────
#[derive(Clone, Default)]
pub struct ZramStats {
    pub size: u64,
    pub orig: u64,
    pub compr: u64,
    pub used: u64,
}

impl ZramStats {
    /// Quanto do zram está cheio, em %.
    pub fn pct(&self) -> f64 {
        100.0 * self.orig as f64 / self.size.max(1) as f64
    }
}

pub struct Zram {
    devs: Vec<(String, String)>, // (disksize, mm_stat)
    pub alg: String,
    pub stats: Option<ZramStats>,
    buf: String,
}

impl Zram {
    pub fn new() -> Self {
        let mut names: Vec<String> = std::fs::read_dir("/sys/block")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("zram"))
            .collect();
        names.sort();
        let mut z = Zram {
            devs: names.iter().map(|n| (format!("/sys/block/{n}/disksize"), format!("/sys/block/{n}/mm_stat"))).collect(),
            alg: "?".into(),
            stats: None,
            buf: String::new(),
        };
        z.sample();
        // algoritmo do primeiro dispositivo ativo: o que está entre colchetes
        for n in &names {
            let mut b = String::new();
            if read_int(&format!("/sys/block/{n}/disksize"), &mut b).unwrap_or(0) == 0 {
                continue;
            }
            read_into(&format!("/sys/block/{n}/comp_algorithm"), &mut b);
            if let Some(alg) = selected_alg(&b) {
                z.alg = alg.to_string();
            }
            break;
        }
        z
    }

    pub fn sample(&mut self) {
        let mut out: Option<ZramStats> = None;
        for (psize, pmm) in &self.devs {
            let size = read_int(psize, &mut self.buf).unwrap_or(0);
            if size <= 0 || !read_into(pmm, &mut self.buf) {
                continue;
            }
            let mut it = self.buf.split_ascii_whitespace().map(|v| v.parse::<u64>().unwrap_or(0));
            let (Some(a), Some(b), Some(c)) = (it.next(), it.next(), it.next()) else { continue };
            let o = out.get_or_insert_with(ZramStats::default);
            o.size += size as u64;
            o.orig += a;
            o.compr += b;
            o.used += c;
        }
        self.stats = out;
    }
}

/// Em `lzo lzo-rle [zstd] lz4`, o algoritmo em uso é o que está entre colchetes.
fn selected_alg(txt: &str) -> Option<&str> {
    let (a, e) = (txt.find('[')?, txt.find(']')?);
    (e > a).then(|| &txt[a + 1..e])
}

// ───────────────────────────── processador: dados fixos ─────────────────────────────
/// O que não muda enquanto o programa roda.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct CpuInfo {
    /// núcleos físicos
    pub cores: Option<usize>,
    /// CPUs lógicas ligadas
    pub logical: Option<usize>,
    pub sockets: Option<usize>,
    /// soma dos caches L3, em bytes
    pub l3: Option<u64>,
    /// "VT-x" (Intel) ou "AMD-V"; `None` = o processador não oferece ou está
    /// desligada na BIOS
    pub virt: Option<&'static str>,
    /// o próprio sistema está rodando dentro de uma máquina virtual
    pub in_vm: bool,
}

const CPU_DIR: &str = "/sys/devices/system/cpu";

/// Números das CPUs lógicas que existem em /sys (com a pasta `sub`), em ordem.
fn cpu_ids(sub: &str) -> Vec<usize> {
    let mut v: Vec<usize> = std::fs::read_dir(CPU_DIR)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_prefix("cpu")?.parse().ok())
        .filter(|id| std::path::Path::new(&format!("{CPU_DIR}/cpu{id}/{sub}")).exists())
        .collect();
    v.sort_unstable();
    v
}

/// "8192K" → bytes (tamanho de cache no /sys)
fn cache_size(v: &str) -> Option<u64> {
    let v = v.trim();
    let nd = v.bytes().take_while(u8::is_ascii_digit).count();
    let n: u64 = v[..nd].parse().ok()?;
    match &v[nd..] {
        "" => Some(n),
        "K" => Some(n << 10),
        "M" => Some(n << 20),
        _ => None,
    }
}

/// (virtualização, dentro de VM) pelas flags do /proc/cpuinfo
fn virt_flags(cpuinfo: &str) -> (Option<&'static str>, bool) {
    let Some(flags) = cpuinfo.lines().find(|l| l.starts_with("flags")).and_then(|l| l.split_once(':')) else { return (None, false) };
    let tem = |f: &str| flags.1.split_ascii_whitespace().any(|x| x == f);
    let virt = if tem("vmx") {
        Some("VT-x")
    } else if tem("svm") {
        Some("AMD-V")
    } else {
        None
    };
    (virt, tem("hypervisor"))
}

impl CpuInfo {
    pub fn read() -> Self {
        let mut b = String::new();
        // CPU desligada não tem a pasta topology
        let ids = cpu_ids("topology");
        let (mut cores, mut pkgs, mut l3s) = (HashSet::new(), HashSet::new(), HashMap::new());
        for id in &ids {
            let base = format!("{CPU_DIR}/cpu{id}");
            // sem physical_package_id (alguns ARM) vale um soquete só
            let pkg = read_int(&format!("{base}/topology/physical_package_id"), &mut b).unwrap_or(0);
            pkgs.insert(pkg);
            if let Some(core) = read_int(&format!("{base}/topology/core_id"), &mut b) {
                cores.insert((pkg, core));
            }
            for i in 0..8 {
                let c = format!("{base}/cache/index{i}");
                match read_int(&format!("{c}/level"), &mut b) {
                    Some(3) => {}
                    Some(_) => continue,
                    None => break,
                }
                // cada L3 aparece uma vez por CPU que o usa: conta uma só
                if let Some(quem) = read_word(&format!("{c}/shared_cpu_list"), &mut b)
                    && let Some(sz) = read_word(&format!("{c}/size"), &mut b).and_then(|v| cache_size(&v))
                {
                    l3s.insert(quem, sz);
                }
            }
        }
        let n = |v: usize| (v > 0).then_some(v);
        read_into("/proc/cpuinfo", &mut b);
        let (virt, in_vm) = virt_flags(&b);
        CpuInfo {
            cores: n(cores.len()),
            logical: n(ids.len()),
            sockets: n(pkgs.len()),
            l3: (!l3s.is_empty()).then(|| l3s.values().sum()),
            virt,
            in_vm,
        }
    }
}

// ───────────────────────────── clock da CPU ─────────────────────────────
/// Clock atual da CPU. Sem cpufreq (VMs), usa o `cpu MHz` do /proc/cpuinfo.
#[derive(Default)]
pub struct CpuFreq {
    /// caminhos de scaling_cur_freq, um por CPU lógica
    paths: Vec<String>,
    gov_path: Option<String>,
    /// clock médio de agora entre as CPUs lógicas, em kHz
    pub avg: Option<u64>,
    /// clock máximo que o processador alcança, em kHz
    pub hw_max: Option<u64>,
    /// governador de energia ("schedutil", "powersave"…)
    pub governor: Option<String>,
    buf: String,
}

/// Média de uma lista de clocks em kHz; `None` se vazia.
fn media(it: impl Iterator<Item = u64>) -> Option<u64> {
    let (n, soma) = it.filter(|v| *v > 0).fold((0u64, 0u64), |(n, s), v| (n + 1, s + v));
    (n > 0).then(|| soma / n)
}

/// Clocks "cpu MHz : 3690.428" do /proc/cpuinfo, em kHz.
fn cpuinfo_khz(txt: &str) -> impl Iterator<Item = u64> {
    txt.lines()
        .filter(|l| l.starts_with("cpu MHz"))
        .filter_map(|l| l.split_once(':')?.1.trim().parse::<f64>().ok())
        .map(|mhz| (mhz * 1000.0) as u64)
}

impl CpuFreq {
    pub fn new() -> Self {
        let mut f = CpuFreq::default();
        for id in cpu_ids("cpufreq") {
            let base = format!("{CPU_DIR}/cpu{id}/cpufreq");
            let hw = read_int(&format!("{base}/cpuinfo_max_freq"), &mut f.buf).and_then(|v| u64::try_from(v).ok()).filter(|v| *v > 0);
            f.hw_max = f.hw_max.max(hw);
            f.paths.push(format!("{base}/scaling_cur_freq"));
            f.gov_path.get_or_insert_with(|| format!("{base}/scaling_governor"));
        }
        f.sample();
        f
    }

    pub fn sample(&mut self) {
        let b = &mut self.buf;
        let mut r = media(self.paths.iter().filter_map(|p| read_int(p, b)?.try_into().ok()));
        if r.is_none() && read_into("/proc/cpuinfo", b) {
            r = media(cpuinfo_khz(b));
        }
        self.avg = r;
        self.governor = self.gov_path.as_ref().and_then(|p| read_word(p, b));
    }
}

// ───────────────────────────── pressão (PSI) ─────────────────────────────
/// Parte do tempo (%, média de 10 s) em que algo ficou esperando o recurso.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pressure {
    /// pelo menos uma tarefa esperando
    pub some: f64,
    /// todas as tarefas esperando ao mesmo tempo
    pub full: Option<f64>,
}

/// /proc/pressure: `None` onde o kernel não tem PSI ou não deixa ler.
#[derive(Default)]
pub struct Psi {
    pub cpu: Option<Pressure>,
    pub mem: Option<Pressure>,
    pub io: Option<Pressure>,
    buf: String,
}

fn parse_psi(txt: &str) -> Option<Pressure> {
    let avg10 = |tipo: &str| {
        let l = txt.lines().find_map(|l| l.strip_prefix(tipo))?;
        l.split_ascii_whitespace().find_map(|f| f.strip_prefix("avg10="))?.parse().ok()
    };
    Some(Pressure { some: avg10("some ")?, full: avg10("full ") })
}

impl Psi {
    pub fn sample(&mut self) {
        let b = &mut self.buf;
        let mut le = |q: &str| if read_into(&format!("/proc/pressure/{q}"), b) { parse_psi(b) } else { None };
        (self.cpu, self.mem, self.io) = (le("cpu"), le("memory"), le("io"));
    }
}

// ───────────────────────────── contagens ─────────────────────────────
/// Quantos processos e arquivos abertos o sistema tem.
#[derive(Default)]
pub struct Counts {
    /// processos de verdade, sem as threads do kernel
    pub procs: Option<u32>,
    /// descritores de arquivo abertos no sistema todo
    pub fds: Option<u64>,
    tick: u32,
    buf: String,
}

impl Counts {
    /// Pode chamar a cada segundo: listar o /proc custa mais, então os
    /// processos só são recontados a cada 3 chamadas.
    pub fn sample(&mut self) {
        let b = &mut self.buf;
        self.fds = if read_into("/proc/sys/fs/file-nr", b) { b.split_ascii_whitespace().next().and_then(|v| v.parse().ok()) } else { None };
        if self.tick.is_multiple_of(3) {
            self.procs = count_procs(b);
        }
        self.tick = self.tick.wrapping_add(1);
    }
}

fn count_procs(b: &mut String) -> Option<u32> {
    let eh_pid = |e: &std::fs::DirEntry| e.file_name().as_encoded_bytes().iter().all(u8::is_ascii_digit);
    let todos = std::fs::read_dir("/proc").ok()?.flatten().filter(eh_pid).count() as u32;
    // Os filhos do kthreadd são as threads do kernel: uma leitura só, em vez de
    // abrir o stat de todos. Num container o PID 2 é um processo comum.
    let mut k = 0;
    if read_into("/proc/2/comm", b) && b.trim_end() == "kthreadd" {
        if !read_into("/proc/2/task/2/children", b) {
            return None; // kernel sem essa lista: não dá para separar
        }
        k = b.split_ascii_whitespace().count() as u32 + 1;
    }
    Some(todos.saturating_sub(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_calcula_uso_por_nucleo_entre_duas_leituras() {
        let mut cpu = Cpu::default();
        cpu.update("cpu  100 0 100 1800 0 0 0 0 0 0\ncpu0 100 0 100 800 0 0 0 0 0 0\ncpu1 0 0 0 1000 0 0 0 0 0 0\nintr 1 2\n");
        assert_eq!(cpu.per, [0.0, 0.0]);
        // cpu0: +100 ocupado em +200 no total = 50%; cpu1 só ficou parada
        cpu.update("cpu  150 0 150 2000 0 0 0 0 0 0\ncpu0 150 0 150 900 0 0 0 0 0 0\ncpu1 0 0 0 1100 0 0 0 0 0 0\n");
        assert_eq!(cpu.per, [50.0, 0.0]);
        assert_eq!(cpu.total, 25.0);
        assert_eq!(cpu.ids, [0, 1]);
    }

    #[test]
    fn cpu_iowait_conta_como_parado_e_cpu_desligada_some() {
        let mut cpu = Cpu::default();
        cpu.update("cpu0 0 0 0 0 0 0 0 0\ncpu2 0 0 0 0 0 0 0 0\n");
        cpu.update("cpu0 10 0 0 0 90 0 0 0\ncpu2 0 0 0 100 0 0 0 0\n");
        assert_eq!(cpu.per, [10.0, 0.0]);
        assert_eq!(cpu.ids, [0, 2]);
    }

    #[test]
    fn load_le_as_tres_medias_e_as_threads() {
        let mut l = Load::default();
        l.update("0.52 1.61 12.70 3/1234 5678\n");
        assert_eq!(l.avg, Some([0.52, 1.61, 12.70]));
        assert_eq!(l.threads, 1234);
        // conteúdo quebrado não deixa número velho na tela
        l.update("0.52 abc\n");
        assert_eq!(l.avg, None);
    }

    #[test]
    fn uptime_pega_so_o_primeiro_campo() {
        assert_eq!(uptime_secs("93784.91 701234.55\n"), Some(93784));
        assert_eq!(uptime_secs(""), None);
        assert_eq!(uptime_secs("-1 0"), None);
    }

    #[test]
    fn mem_le_meminfo_como_o_psutil() {
        let mut m = Mem::default();
        m.update(
            "MemTotal:        8000 kB\nMemFree:         1000 kB\nMemAvailable:    6000 kB\nBuffers:          100 kB\n\
             Cached:          2000 kB\nSwapCached:         0 kB\nSReclaimable:     300 kB\nSwapTotal:       4000 kB\n\
             SwapFree:        3000 kB\n",
        );
        assert_eq!((m.total, m.available, m.used), (8000 * 1024, 6000 * 1024, 2000 * 1024));
        assert_eq!(m.percent, 25.0);
        assert_eq!((m.swap_total, m.swap_used), (4000 * 1024, 1000 * 1024));
    }

    const DMI: &str = "Memory Device\n\tSize: 4 GB\n\tType: DDR3\n\tSpeed: 1600 MT/s\n\
                       \tConfigured Memory Speed: 1333 MT/s\nMemory Device\n\tSize: No Module Installed\n\
                       \tType: Unknown\n\tSpeed: Unknown\nMemory Device\n\tSize: 4096 MB\n\tType: DDR3\n";

    #[test]
    fn ram_info_prefere_a_velocidade_configurada_e_conta_pentes() {
        assert_eq!(ram_info_text(DMI, 8 << 30), "8192 MB  ·  DDR3 1333 MT/s  ·  2 pentes");
        assert_eq!(ram_info_text("\tSize: 8 GB\n\tType: DDR4\n\tSpeed: 2400 MHz\n", 8 << 30), "8192 MB  ·  DDR4 2400 MHz  ·  1 pente");
    }

    #[test]
    fn ram_info_percebe_cache_de_outros_pentes() {
        // cache de 2×4 GB, mas o kernel vê 11,6 GiB (pôs mais um pente)
        let total = 11_900u64 << 20;
        assert_eq!(ram_info_text(DMI, total), "11900 MB  ·  pentes mudaram: rode  aerotop --ram");
        // tirou um pente: cache diz 8 GB, kernel vê 3,8 GiB
        assert_eq!(ram_info_text(DMI, 3_900 << 20), "3900 MB  ·  pentes mudaram: rode  aerotop --ram");
        // 8 GB instalados, kernel vê 7,7 GiB (reservas): cache continua valendo
        assert_eq!(ram_info_text(DMI, 7_885 << 20), "7885 MB  ·  DDR3 1333 MT/s  ·  2 pentes");
    }

    #[test]
    fn ram_info_sem_cache_ensina_o_comando() {
        assert_eq!(ram_info_text("", 8 << 30), "8192 MB  ·  velocidade: rode  aerotop --ram");
    }

    #[test]
    fn zram_pega_o_algoritmo_entre_colchetes() {
        assert_eq!(selected_alg("lzo lzo-rle [zstd] lz4\n"), Some("zstd"));
        assert_eq!(selected_alg("lzo zstd\n"), None);
    }

    #[test]
    fn ram_info_le_o_formato_do_dmidecode_3_7() {
        let novo = DMI.replace("4 GB", "4 GiB").replace("4096 MB", "4096 MiB");
        assert_eq!(ram_info_text(&novo, 8 << 30), "8192 MB  ·  DDR3 1333 MT/s  ·  2 pentes");
        // um pente de 4 GiB no cache, 16 GB na máquina
        assert_eq!(ram_info_text("\tSize: 4 GiB\n\tType: DDR3\n", 16 << 30), "16384 MB  ·  pentes mudaram: rode  aerotop --ram");
        assert_eq!(ram_size(" 1 TiB"), Some(1 << 40));
        assert_eq!(ram_size(" 512 kB"), None);
        assert_eq!(ram_size(" No Module Installed"), None);
    }

    #[test]
    fn ram_info_nao_acusa_troca_por_causa_do_video_integrado() {
        // 2×4 GB, vídeo integrado com mais de 2 GB: o kernel vê 5800 MB
        let total = 5_800u64 << 20;
        let ok = "5800 MB  ·  DDR3 1333 MT/s  ·  2 pentes";
        assert_eq!(ram_info_text(DMI, total), ok);
        // com a marca, vale a comparação com a RAM da época
        assert_eq!(ram_info_text(&format!("{}{DMI}", ram_cache_header(total)), total), ok);
        assert_eq!(ram_info_text(&format!("{}{DMI}", ram_cache_header(total + (40 << 20))), total), ok);
        let mudou = "5800 MB  ·  pentes mudaram: rode  aerotop --ram";
        assert_eq!(ram_info_text(&format!("{}{DMI}", ram_cache_header(7_800 << 20)), total), mudou);
    }

    #[test]
    fn ram_info_lpddr_e_maquina_virtual() {
        let lp = "\tSize: 8 GB\n\tType: LPDDR5\n\tSpeed: 6400 MT/s\n\tSize: 8 GB\n\tType: LPDDR5\n";
        assert_eq!(ram_info_text(lp, 15 << 30), "15360 MB  ·  LPDDR5 6400 MT/s  ·  2 pentes");
        // QEMU não diz tipo nem velocidade: rodar o --ram de novo não adianta
        assert_eq!(ram_info_text("\tSize: 4 GB\n\tType: RAM\n\tSpeed: Unknown\n", 4 << 30), "4096 MB  ·  1 pente");
    }

    #[test]
    fn composicao_da_memoria_soma_o_total() {
        let mut m = Mem::default();
        m.update("MemTotal: 8000 kB\nMemFree: 1000 kB\nMemAvailable: 6000 kB\nShmem: 300 kB\nDirty: 0 kB\nCommitted_AS: 9000 kB\n");
        let c = m.comp;
        assert_eq!(m.used + c.reclaim.unwrap() + c.free.unwrap(), m.total);
        assert_eq!((c.shared, c.dirty, c.committed), (Some(300 << 10), Some(0), Some(9000 << 10)));
        // o que o kernel não informou fica sem valor, e não 0
        m.update("MemTotal: 8000 kB\nMemAvailable: 6000 kB\n");
        assert_eq!((m.comp.free, m.comp.dirty), (None, None));
        // disponível menor que o livre
        m.update("MemTotal: 8000 kB\nMemFree: 1000 kB\nMemAvailable: 900 kB\n");
        assert_eq!((m.comp.free, m.comp.reclaim), (Some(900 << 10), Some(0)));
        assert_eq!(m.used + 900 * 1024, m.total);
    }

    #[test]
    fn psi_le_a_media_de_10_s() {
        let txt = "some avg10=1.25 avg60=0.00 avg300=0.42 total=84\nfull avg10=0.50 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(parse_psi(txt), Some(Pressure { some: 1.25, full: Some(0.5) }));
        // kernel antigo: /proc/pressure/cpu só tem a linha "some"
        assert_eq!(parse_psi("some avg10=0.10 avg60=0 avg300=0 total=1\n"), Some(Pressure { some: 0.1, full: None }));
        assert_eq!(parse_psi(""), None);
    }

    #[test]
    fn clock_medio() {
        assert_eq!(media([1_600_000, 3_800_000].into_iter()), Some(2_700_000));
        assert_eq!(media(std::iter::empty()), None);
        let info = "processor\t: 0\ncpu MHz\t\t: 3690.428\ncpu cores\t: 4\nprocessor\t: 1\ncpu MHz\t\t: 1600.000\n";
        assert_eq!(cpuinfo_khz(info).collect::<Vec<_>>(), [3_690_428, 1_600_000]);
    }

    #[test]
    fn cache_e_virtualizacao() {
        assert_eq!(cache_size("8192K"), Some(8 << 20));
        assert_eq!(cache_size("32M\n"), Some(32 << 20));
        assert_eq!(cache_size("?"), None);
        assert_eq!(virt_flags("processor : 0\nflags\t\t: fpu vmx sse\n"), (Some("VT-x"), false));
        assert_eq!(virt_flags("flags\t: fpu svm hypervisor\n"), (Some("AMD-V"), true));
        // "svm_lock" não é "svm"
        assert_eq!(virt_flags("flags\t: fpu svm_lock\n"), (None, false));
        assert_eq!(virt_flags(""), (None, false));
    }
}
