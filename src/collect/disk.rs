//! Discos físicos: atividade, leitura e gravação pelo /proc/diskstats; modelo,
//! tipo e espaço usado pelo /sys e pelas montagens.
use crate::util::{limpa, read_int, read_into, read_word, unescape};
use std::collections::HashSet;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskKind {
    Ssd,
    Hd,
    Usb,
    /// cartão SD ou memória eMMC soldada
    Cartao,
    /// disco de máquina virtual (o tipo de verdade só o hospedeiro sabe)
    Virtual,
}

impl DiskKind {
    pub fn label(self) -> &'static str {
        match self {
            DiskKind::Ssd => "SSD",
            DiskKind::Hd => "HD",
            DiskKind::Usb => "USB",
            DiskKind::Cartao => "SD",
            DiskKind::Virtual => "VM",
        }
    }
}

/// Espaço de um sistema de arquivos, em bytes (mesmas contas do `df`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Space {
    pub total: u64,
    pub used: u64,
    /// livre para usuários comuns (o ext4 reserva uma parte para o root)
    pub avail: u64,
}

/// Uma partição montada. Se ela aparece em vários lugares (bind, subvolumes do
/// btrfs), fica só o caminho mais curto.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub path: String,
    pub fs: String,
    /// `None` quando não dá para perguntar sem risco de travar (FUSE) ou falhou
    pub space: Option<Space>,
    /// "maior:menor" ou, no btrfs, o /dev de origem: identifica a partição
    dev: String,
}

pub struct DiskDev {
    /// "sda", "nvme0n1"
    pub name: String,
    pub model: Option<String>,
    pub kind: DiskKind,
    /// bytes
    pub size: u64,
    /// % do tempo com alguma operação em andamento
    pub active: Option<f64>,
    /// bytes/s
    pub read: Option<f64>,
    pub write: Option<f64>,
    /// operações/s
    pub ops: Option<f64>,
    /// tempo médio de resposta em ms; `None` sem nenhuma operação no intervalo
    pub resp_ms: Option<f64>,
    pub mounts: Vec<Mount>,
    prev: Option<Counters>,
    seen: bool,
}

impl DiskDev {
    /// Soma das partições montadas (`total` é só delas, não do disco inteiro).
    pub fn space(&self) -> Option<Space> {
        let mut it = self.mounts.iter().filter_map(|m| m.space);
        let first = it.next()?;
        Some(it.fold(first, |a, b| Space { total: a.total + b.total, used: a.used + b.used, avail: a.avail + b.avail }))
    }

    /// Disco inventado, para os testes.
    #[cfg(test)]
    pub fn falso(name: &str, montado: &[(&str, Option<Space>)]) -> DiskDev {
        let mounts = montado.iter().map(|(p, s)| Mount { path: p.to_string(), fs: "ext4".into(), space: *s, dev: String::new() });
        DiskDev {
            name: name.into(),
            model: None,
            kind: DiskKind::Hd,
            size: 1,
            active: None,
            read: None,
            write: None,
            ops: None,
            resp_ms: None,
            mounts: mounts.collect(),
            prev: None,
            seen: true,
        }
    }

    fn update(&mut self, cur: Counters, dt: f64) {
        let d = self.prev.replace(cur).and_then(|p| cur.since(&p));
        // contador que voltou = outro disco com o mesmo nome: só vira base
        self.active = d.map(|d| (d.busy_ms as f64 / (dt * 10.0)).min(100.0));
        self.read = d.map(|d| d.rsec as f64 * 512.0 / dt);
        self.write = d.map(|d| d.wsec as f64 * 512.0 / dt);
        self.ops = d.map(|d| d.ops as f64 / dt);
        self.resp_ms = d.filter(|d| d.ops > 0).map(|d| d.wait_ms as f64 / d.ops as f64);
    }
}

/// Contadores de um disco. O setor ali é sempre de 512 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Counters {
    ops: u64,
    rsec: u64,
    wsec: u64,
    /// soma do tempo de espera de todas as operações
    wait_ms: u64,
    /// tempo com ao menos uma operação em andamento
    busy_ms: u64,
}

impl Counters {
    fn since(&self, p: &Counters) -> Option<Counters> {
        Some(Counters {
            ops: self.ops.checked_sub(p.ops)?,
            rsec: self.rsec.checked_sub(p.rsec)?,
            wsec: self.wsec.checked_sub(p.wsec)?,
            wait_ms: self.wait_ms.checked_sub(p.wait_ms)?,
            busy_ms: self.busy_ms.checked_sub(p.busy_ms)?,
        })
    }
}

/// Uma linha de /proc/diskstats: (disco, contadores).
fn diskstats_line(line: &str) -> Option<(&str, Counters)> {
    let mut it = line.split_ascii_whitespace();
    let name = it.nth(2)?;
    let mut f = [0u64; 10];
    for v in &mut f {
        *v = it.next()?.parse().ok()?;
    }
    // leituras, agrupadas, setores, ms; o mesmo para escritas; em andamento; ms ocupado
    let [reads, _, rsec, rms, writes, _, wsec, wms, _, busy_ms] = f;
    Some((name, Counters { ops: reads + writes, rsec, wsec, wait_ms: rms + wms, busy_ms }))
}

pub struct Disk {
    /// discos físicos, em ordem de nome
    pub list: Vec<DiskDev>,
    /// soma de todos: (operações/s, leitura B/s, escrita B/s)
    pub rate: Option<(f64, f64, f64)>,
    prev_t: Instant,
    /// nomes que não são discos físicos (partições, loop, ram, zram, dm…)
    skip: HashSet<String>,
    mountinfo: String,
    space_t: Option<Instant>,
    buf: String,
}

/// De quanto em quanto tempo o espaço usado é lido de novo.
const SPACE_EVERY: Duration = Duration::from_secs(10);

impl Disk {
    pub fn new() -> Self {
        let mut d = Disk {
            list: Vec::new(),
            rate: None,
            prev_t: Instant::now(),
            skip: HashSet::new(),
            mountinfo: String::new(),
            space_t: None,
            buf: String::new(),
        };
        d.sample();
        d
    }

    /// Atividade e taxas desde a última chamada.
    pub fn sample(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.prev_t).as_secs_f64();
        // leitura colada na anterior (troca de aba): o tempo ocupado vem em ms
        // e daria um número sem sentido; os valores de antes continuam valendo
        if dt < 0.2 && !self.list.is_empty() {
            return;
        }
        if !read_into("/proc/diskstats", &mut self.buf) {
            self.rate = None;
            self.list.clear();
            return;
        }
        self.prev_t = now;
        let buf = std::mem::take(&mut self.buf);
        self.update(&buf, dt.max(0.001), find_disk);
        self.buf = buf;
    }

    fn update(&mut self, diskstats: &str, dt: f64, find: impl Fn(&str) -> Found) {
        self.list.iter_mut().for_each(|d| d.seen = false);
        for line in diskstats.lines() {
            let Some((name, cur)) = diskstats_line(line) else { continue };
            if let Some(d) = self.list.iter_mut().find(|d| d.name == name) {
                d.seen = true;
                d.update(cur, dt);
            } else if !self.skip.contains(name) {
                match find(name) {
                    Found::Disk(mut d) => {
                        d.prev = Some(cur);
                        self.list.push(*d);
                        self.space_t = None; // disco novo: procura as montagens dele
                    }
                    Found::NotDisk => {
                        self.skip.insert(name.to_string());
                    }
                    Found::Empty => {}
                }
            }
        }
        self.list.retain(|d| d.seen);
        // sda … sdz, sdaa
        self.list.sort_by(|a, b| (a.name.len(), &a.name).cmp(&(b.name.len(), &b.name)));
        self.rate = self
            .list
            .iter()
            .filter_map(|d| Some((d.ops?, d.read?, d.write?)))
            .fold(None, |s: Option<(f64, f64, f64)>, d| s.map_or(Some(d), |s| Some((s.0 + d.0, s.1 + d.1, s.2 + d.2))));
    }

    /// Montagens, espaço usado e tamanho. Pode chamar a cada segundo com a tela
    /// de disco aberta: o espaço só é relido a cada 10 s ou se algo foi montado.
    pub fn sample_details(&mut self) {
        if !read_into("/proc/self/mountinfo", &mut self.buf) {
            return;
        }
        let changed = self.buf != self.mountinfo;
        if !changed && self.space_t.is_some_and(|t| t.elapsed() < SPACE_EVERY) {
            return;
        }
        self.space_t = Some(Instant::now());
        std::mem::swap(&mut self.buf, &mut self.mountinfo);
        for d in &mut self.list {
            d.mounts.clear();
            d.size = disk_size(&d.name, &mut self.buf);
        }
        // tamanho 0 = tiraram o cartão do leitor
        self.list.retain(|d| d.size > 0);
        for mut m in parse_mounts(&self.mountinfo) {
            let donos = disks_of(&m.dev);
            if !self.list.iter().any(|d| donos.contains(&d.name)) {
                continue; // loop, zram, disco de rede…
            }
            // no FUSE (ntfs-3g) quem responde é um programa, que pode travar
            if !m.fs.starts_with("fuse") {
                m.space = statvfs(&m.path);
            }
            // um volume pode ocupar vários discos (LVM, RAID): aparece em todos
            for d in self.list.iter_mut().filter(|d| donos.contains(&d.name)) {
                d.mounts.push(m.clone());
            }
        }
    }

    /// Disco com maior tempo ativo.
    pub fn busiest(&self) -> Option<&DiskDev> {
        // no empate (tudo parado) fica o primeiro, para o nome não pular na tela
        self.list.iter().filter(|d| d.active.is_some()).reduce(|a, b| if b.active > a.active { b } else { a })
    }

    /// % de tempo ativo do disco mais ocupado.
    pub fn active(&self) -> Option<f64> {
        self.busiest()?.active
    }
}

enum Found {
    Disk(Box<DiskDev>),
    /// leitor de cartão vazio: pode virar disco depois
    Empty,
    NotDisk,
}

/// bytes; 0 quando não há mídia
fn disk_size(name: &str, buf: &mut String) -> u64 {
    read_int(&format!("/sys/block/{name}/size"), buf).and_then(|v| u64::try_from(v).ok()).unwrap_or(0) * 512
}

/// `name` é um disco inteiro de verdade? Partições não têm pasta em /sys/block e
/// zram, loop, ram, dm e md não têm `device`.
fn find_disk(name: &str) -> Found {
    let base = format!("/sys/block/{name}");
    // sr = leitor de CD, fd = disquete; mmcblkNbootN = partes escondidas do eMMC
    let fora = name.starts_with("sr") || name.starts_with("fd") || (name.starts_with("mmcblk") && name.contains("boot"));
    if fora || !std::path::Path::new(&format!("{base}/device")).exists() {
        return Found::NotDisk;
    }
    let mut b = String::new();
    let size = disk_size(name, &mut b);
    if size == 0 {
        return Found::Empty;
    }
    let usb = std::fs::canonicalize(&base).is_ok_and(|p| p.to_string_lossy().contains("/usb"));
    let rota = read_int(&format!("{base}/queue/rotational"), &mut b);
    let model = read_word(&format!("{base}/device/model"), &mut b).or_else(|| read_word(&format!("{base}/device/name"), &mut b));
    // o /sys corta o modelo dos discos SATA em 16 letras; o udev guarda inteiro
    let udev = read_word(&format!("{base}/dev"), &mut b)
        .and_then(|mm| read_into(&format!("/run/udev/data/b{mm}"), &mut b).then(|| udev_model(&b)).flatten());
    let model = match (model, udev) {
        (Some(m), Some(u)) if u.len() <= m.len() => Some(m),
        (m, u) => u.or(m),
    };
    Found::Disk(Box::new(DiskDev {
        name: name.to_string(),
        kind: disk_kind(name, usb, rota, model.as_deref()),
        model,
        size,
        active: None,
        read: None,
        write: None,
        ops: None,
        resp_ms: None,
        mounts: Vec::new(),
        prev: None,
        seen: true,
    }))
}

/// Modelo no banco do udev: `E:ID_MODEL_ENC=SSD\x20120GB\x20\x20…`
fn udev_model(txt: &str) -> Option<String> {
    let v = unescape(txt.lines().find_map(|l| l.strip_prefix("E:ID_MODEL_ENC="))?);
    let v = limpa(v.trim());
    (!v.is_empty()).then_some(v)
}

fn disk_kind(name: &str, usb: bool, rota: Option<i64>, model: Option<&str>) -> DiskKind {
    // o pendrive também se diz "rotacional", por isso o USB vem antes
    if usb {
        DiskKind::Usb
    } else if name.starts_with("mmcblk") {
        DiskKind::Cartao
    } else if name.starts_with("vd") || name.starts_with("xvd") || model.is_some_and(|m| m.contains("QEMU") || m.contains("VBOX")) {
        DiskKind::Virtual
    } else if rota == Some(1) {
        DiskKind::Hd
    } else {
        DiskKind::Ssd
    }
}

/// Partições montadas a partir de /dev, uma entrada por partição.
fn parse_mounts(mountinfo: &str) -> Vec<Mount> {
    let mut v: Vec<Mount> = Vec::new();
    for line in mountinfo.lines() {
        // "41 1 8:3 / /home rw,noatime shared:1 - ext4 /dev/sda3 rw"
        let Some((a, b)) = line.split_once(" - ") else { continue };
        let mut a = a.split(' ').skip(2);
        let (Some(mm), Some(path)) = (a.next(), a.nth(1)) else { continue };
        let mut b = b.split(' ');
        let (Some(fs), Some(src)) = (b.next(), b.next()) else { continue };
        let path = unescape(path);
        // montagem por cima de outra: a de baixo não se vê mais
        v.retain(|m| m.path != path);
        if !src.starts_with("/dev/") {
            continue;
        }
        // btrfs não tem número de dispositivo próprio (0:NN): vale a origem
        let dev = if mm.starts_with("0:") { unescape(src) } else { mm.to_string() };
        v.push(Mount { path, fs: fs.to_string(), space: None, dev });
    }
    v.sort_by(|a, b| (a.path.len(), &a.path).cmp(&(b.path.len(), &b.path)));
    let mut vistos = HashSet::new();
    v.retain(|m| vistos.insert(m.dev.clone()));
    v
}

/// Discos inteiros onde está o dispositivo `dev` ("8:3" ou "/dev/sda3"),
/// passando por LVM, LUKS e RAID.
fn disks_of(dev: &str) -> Vec<String> {
    let path = if dev.starts_with('/') {
        let real = std::fs::canonicalize(dev).ok();
        real.and_then(|p| Some(format!("/sys/class/block/{}", p.file_name()?.to_str()?)))
    } else {
        Some(format!("/sys/dev/block/{dev}"))
    };
    let mut out = Vec::new();
    if let Some(p) = path.and_then(|p| std::fs::canonicalize(p).ok()) {
        disks_under(&p, 0, &mut out);
    }
    out
}

fn disks_under(p: &std::path::Path, nivel: u32, out: &mut Vec<String>) {
    let slaves: Vec<_> = std::fs::read_dir(p.join("slaves")).into_iter().flatten().flatten().collect();
    if !slaves.is_empty() && nivel < 8 {
        for s in slaves {
            if let Ok(s) = std::fs::canonicalize(s.path()) {
                disks_under(&s, nivel + 1, out);
            }
        }
        return;
    }
    let disco = if p.join("partition").exists() { p.parent() } else { Some(p) };
    if let Some(n) = disco.and_then(|d| d.file_name()).and_then(|n| n.to_str())
        && !out.iter().any(|o| o == n)
    {
        out.push(n.to_string());
    }
}

fn statvfs(path: &str) -> Option<Space> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: os ponteiros valem durante a chamada; a estrutura só é lida se ela deu certo.
    let s = unsafe {
        if libc::statvfs(c.as_ptr(), s.as_mut_ptr()) != 0 {
            return None;
        }
        s.assume_init()
    };
    let bl = s.f_frsize as u64;
    let sp = Space {
        total: s.f_blocks as u64 * bl,
        used: (s.f_blocks as u64).saturating_sub(s.f_bfree as u64) * bl,
        avail: s.f_bavail as u64 * bl,
    };
    (sp.total > 0).then_some(sp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acha(name: &str) -> Found {
        if name.len() != 3 {
            return Found::NotDisk;
        }
        Found::Disk(Box::new(DiskDev::falso(name, &[])))
    }

    #[test]
    fn diskstats_le_operacoes_setores_e_tempos() {
        let line = "   8       0 sda 1000 50 20000 300 400 60 8000 500 0 700 800 0 0 0 0";
        assert_eq!(diskstats_line(line), Some(("sda", Counters { ops: 1400, rsec: 20000, wsec: 8000, wait_ms: 800, busy_ms: 700 })));
        assert_eq!(diskstats_line("8 0"), None);
        // linha curta: sem valor, e não 0
        assert_eq!(diskstats_line("8 0 sda 1 2 3"), None);
    }

    #[test]
    fn atividade_vem_do_tempo_ocupado_e_nao_das_operacoes() {
        let mut d = Disk {
            list: vec![],
            rate: None,
            prev_t: Instant::now(),
            skip: HashSet::new(),
            mountinfo: String::new(),
            space_t: None,
            buf: String::new(),
        };
        d.update("8 0 sda 0 0 0 0 0 0 0 0 0 0 0\n8 1 sda1 0 0 0 0 0 0 0 0 0 0 0\n8 32 sdc 100 0 0 0 0 0 0 0 0 500 0\n", 1.0, acha);
        // a primeira leitura só serve de base
        assert_eq!((d.rate, d.active()), (None, None));
        // sda: 700 operações, 15% do tempo; sdc: 55 operações, 99% do tempo
        d.update(
            "8 0 sda 700 0 800 70 0 0 0 0 0 150 0\n8 1 sda1 700 0 800 70 0 0 0 0 0 150 0\n8 32 sdc 155 0 2048 1100 0 0 0 0 0 1490 0\n",
            1.0,
            acha,
        );
        let b = d.busiest().unwrap();
        assert_eq!((b.name.as_str(), b.active), ("sdc", Some(99.0)));
        assert_eq!(b.resp_ms, Some(20.0));
        // partição não conta de novo
        assert_eq!(d.rate, Some((755.0, 2848.0 * 512.0, 0.0)));
        // disco trocado (contador voltou): só aquele perde o valor
        d.update("8 0 sda 5 0 8 1 0 0 0 0 0 1 0\n8 32 sdc 155 0 2048 1100 0 0 0 0 0 4490 0\n", 1.0, acha);
        assert_eq!(d.list[0].active, None);
        assert_eq!(d.list[1].active, Some(100.0));
        // disco retirado some da lista
        d.update("8 32 sdc 155 0 2048 1100 0 0 0 0 0 4490 0\n", 1.0, acha);
        assert_eq!(d.list.len(), 1);
    }

    #[test]
    fn montagens_uma_por_particao() {
        let txt = "41 1 8:3 / / rw,noatime shared:1 - ext4 /dev/sda3 rw\n\
                   39 41 0:6 / /dev rw - devtmpfs devtmpfs rw\n\
                   42 41 8:3 /srv /srv/copia rw - ext4 /dev/sda3 rw\n\
                   59 41 8:33 / /mnt/Meus\\040Jogos rw shared:119 - ext4 /dev/sdc1 rw\n\
                   60 41 0:50 /@home /home rw - btrfs /dev/sdb1 rw\n\
                   61 41 0:51 / /mnt/nas rw - nfs4 servidor:/x rw\n\
                   62 41 8:49 / /mnt/coberto rw - ext4 /dev/sdd1 rw\n\
                   63 62 0:60 / /mnt/coberto rw - tmpfs tmpfs rw\n";
        let v: Vec<(String, String)> = parse_mounts(txt).into_iter().map(|m| (m.dev, m.path)).collect();
        let quer = [("8:3", "/"), ("/dev/sdb1", "/home"), ("8:33", "/mnt/Meus Jogos")];
        assert_eq!(v, quer.map(|(a, b)| (a.to_string(), b.to_string())));
    }

    #[test]
    fn tipo_do_disco() {
        assert_eq!(disk_kind("sda", false, Some(0), None), DiskKind::Ssd);
        assert_eq!(disk_kind("sdc", false, Some(1), None), DiskKind::Hd);
        assert_eq!(disk_kind("sdd", true, Some(1), None), DiskKind::Usb);
        assert_eq!(disk_kind("mmcblk0", false, Some(0), None), DiskKind::Cartao);
        assert_eq!(disk_kind("vda", false, Some(1), None), DiskKind::Virtual);
        assert_eq!(disk_kind("sda", false, Some(1), Some("QEMU HARDDISK")), DiskKind::Virtual);
    }

    #[test]
    fn modelo_inteiro_pelo_udev() {
        let txt = "E:ID_MODEL=TOSHIBA_DT01ACA050\nE:ID_MODEL_ENC=TOSHIBA\\x20DT01ACA050\\x20\\x20\n";
        assert_eq!(udev_model(txt).as_deref(), Some("TOSHIBA DT01ACA050"));
        assert_eq!(udev_model("E:ID_BUS=ata\n"), None);
    }
}
