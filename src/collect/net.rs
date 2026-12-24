//! Rede: tráfego por adaptador (/proc/net/dev), escolha do adaptador
//! principal, endereço IPv4 e dados do Wi-Fi.
use crate::util::{limpa, read_int, read_into};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NicKind {
    Wifi,
    Cabo,
    /// modem 4G/5G
    Movel,
    /// sem placa por trás (container, VPN): só aparece quando não há nenhuma física
    Virtual,
}

impl NicKind {
    pub fn label(self) -> &'static str {
        match self {
            NicKind::Wifi => "Wi-Fi",
            NicKind::Cabo => "Cabo",
            NicKind::Movel => "Móvel",
            NicKind::Virtual => "Virtual",
        }
    }
}

/// Um adaptador de rede.
pub struct Nic {
    pub name: String,
    pub kind: NicKind,
    /// bytes/s
    pub rx: Option<f64>,
    pub tx: Option<f64>,
    /// bytes desde que o adaptador ligou
    pub rx_total: u64,
    pub tx_total: u64,
    /// pacotes descartados, recebidos + enviados
    pub drops: u64,
    /// velocidade do link em bit/s; no Wi-Fi é a negociada, bem acima da real
    pub speed: Option<u64>,
    /// nome da rede Wi-Fi
    pub ssid: Option<String>,
    /// qualidade do sinal Wi-Fi, 0–100
    pub signal: Option<f64>,
    pub ipv4: Option<Ipv4Addr>,
    seen: bool,
}

impl Nic {
    /// Adaptador inventado, ainda sem taxas, para os testes.
    #[cfg(test)]
    pub fn falso(name: &str, kind: NicKind) -> Nic {
        Nic {
            name: name.into(),
            kind,
            rx: None,
            tx: None,
            rx_total: u64::MAX,
            tx_total: 0,
            drops: u64::MAX,
            speed: None,
            ssid: None,
            signal: None,
            ipv4: None,
            seen: true,
        }
    }

    /// Uso do link em % (0–100). `None` se a velocidade não é conhecida e
    /// também no Wi-Fi, onde ela muda toda hora e não é a capacidade de verdade.
    pub fn util(&self) -> Option<f64> {
        let speed = self.speed.filter(|_| self.kind != NicKind::Wifi)?;
        Some(link_util(self.rx?.max(self.tx?), speed as f64))
    }
}

/// O link é full duplex (a velocidade vale para cada lado), então o que se
/// compara com a velocidade é a direção mais cheia (`peak`, em bytes/s).
fn link_util(peak: f64, bits: f64) -> f64 {
    (100.0 * peak * 8.0 / bits).min(100.0)
}

pub struct Net {
    /// todos menos o `lo`, inclusive os virtuais
    all: Vec<Nic>,
    main: Option<usize>,
    prev_t: Instant,
    /// adaptadores da rota padrão, do preferido para o reserva
    routes: Vec<String>,
    routes_t: Option<Instant>,
    addrs_t: Option<Instant>,
    buf: String,
}

/// De quanto em quanto tempo rotas, velocidade do cabo e endereços são relidos.
const SLOW: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
struct Line<'a> {
    nic: &'a str,
    rx: u64,
    tx: u64,
    drops: u64,
}

/// Uma linha de /proc/net/dev.
fn netdev_line(line: &str) -> Option<Line<'_>> {
    let (nic, rest) = line.split_once(':')?;
    let mut f = [0u64; 12];
    let mut it = rest.split_ascii_whitespace();
    for v in &mut f {
        *v = it.next()?.parse().ok()?;
    }
    // recebidos: bytes, pacotes, erros, descartados + 4; os mesmos nos enviados
    Some(Line { nic: nic.trim(), rx: f[0], tx: f[8], drops: f[3] + f[11] })
}

/// Adaptadores com rota padrão em /proc/net/route, pela menor métrica.
fn default_routes(txt: &str) -> Vec<String> {
    let mut v: Vec<(u32, &str)> = txt
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_ascii_whitespace().collect();
            // destino e máscara zerados, rota ligada (RTF_UP)
            let up = u32::from_str_radix(f.get(3)?, 16).ok()? & 1 != 0;
            (up && *f.get(1)? == "00000000" && *f.get(7)? == "00000000").then_some(())?;
            Some((f.get(6)?.parse().ok()?, *f.first()?))
        })
        .collect();
    v.sort_by_key(|r| r.0);
    v.into_iter().map(|(_, n)| n.to_string()).collect()
}

impl Net {
    pub fn new() -> Self {
        let mut n = Net {
            all: Vec::new(),
            main: None,
            prev_t: Instant::now(),
            routes: Vec::new(),
            routes_t: None,
            addrs_t: None,
            buf: String::new(),
        };
        n.sample();
        n
    }

    /// Rede inventada, para os testes; o primeiro adaptador é o principal.
    #[cfg(test)]
    pub fn falsa(all: Vec<Nic>) -> Self {
        let main = (!all.is_empty()).then_some(0);
        Net { all, main, prev_t: Instant::now(), routes: Vec::new(), routes_t: None, addrs_t: None, buf: String::new() }
    }

    /// Adaptadores que interessam: os físicos ou, se não houver nenhum (dentro
    /// de um container), os virtuais.
    pub fn nics(&self) -> impl Iterator<Item = &Nic> {
        let fis = self.has_physical();
        self.all.iter().filter(move |n| !fis || n.kind != NicKind::Virtual)
    }

    /// O adaptador por onde o tráfego sai.
    pub fn main(&self) -> Option<&Nic> {
        self.all.get(self.main?)
    }

    fn has_physical(&self) -> bool {
        self.all.iter().any(|n| n.kind != NicKind::Virtual)
    }

    /// Tráfego desde a última chamada.
    pub fn sample(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.prev_t).as_secs_f64();
        // leitura colada na anterior (troca de aba): os valores ainda valem
        if dt < 0.2 && !self.all.is_empty() {
            return;
        }
        if !read_into("/proc/net/dev", &mut self.buf) {
            // sem leitura não há taxa: melhor '--' que a de antes
            self.all.iter_mut().for_each(|n| (n.rx, n.tx) = (None, None));
            return;
        }
        self.prev_t = now;
        let buf = std::mem::take(&mut self.buf);
        let mudou = self.update(&buf, dt.max(0.001), nic_kind);
        self.buf = buf;
        if mudou || self.routes_t.is_none_or(|t| t.elapsed() >= SLOW) {
            self.routes_t = Some(now);
            self.routes = if read_into("/proc/net/route", &mut self.buf) { default_routes(&self.buf) } else { Vec::new() };
            for n in self.all.iter_mut().filter(|n| n.kind == NicKind::Cabo) {
                // -1 ou erro com o cabo desligado
                let mbit = read_int(&format!("/sys/class/net/{}/speed", n.name), &mut self.buf);
                n.speed = mbit.filter(|v| *v > 0).map(|v| v as u64 * 1_000_000);
            }
        }
        self.main = self.pick_main(lowers);
    }

    /// Aplica um novo /proc/net/dev. `true` se entrou ou saiu algum adaptador.
    fn update(&mut self, netdev: &str, dt: f64, kind: impl Fn(&str) -> NicKind) -> bool {
        let mut mudou = false;
        self.all.iter_mut().for_each(|n| n.seen = false);
        for l in netdev.lines().filter_map(netdev_line).filter(|l| l.nic != "lo") {
            if let Some(n) = self.all.iter_mut().find(|n| n.name == l.nic) {
                n.seen = true;
                // contador que voltou = adaptador religado: só vira base
                n.rx = l.rx.checked_sub(n.rx_total).map(|d| d as f64 / dt);
                n.tx = l.tx.checked_sub(n.tx_total).map(|d| d as f64 / dt);
                (n.rx_total, n.tx_total, n.drops) = (l.rx, l.tx, l.drops);
            } else {
                mudou = true;
                self.all.push(Nic {
                    name: l.nic.to_string(),
                    kind: kind(l.nic),
                    rx: None,
                    tx: None,
                    rx_total: l.rx,
                    tx_total: l.tx,
                    drops: l.drops,
                    speed: None,
                    ssid: None,
                    signal: None,
                    ipv4: None,
                    seen: true,
                });
            }
        }
        let antes = self.all.len();
        // o principal é um índice: guarda o nome para achar de novo depois
        let main = self.main().map(|n| n.name.clone());
        self.all.retain(|n| n.seen);
        self.main = main.and_then(|m| self.all.iter().position(|n| n.name == m));
        mudou || antes != self.all.len()
    }

    /// O da rota padrão; se ela passa por um virtual (ponte, VLAN, VPN), a placa
    /// física por baixo dele. Sem rota, o mais ocupado. Nunca soma os dois: o
    /// mesmo pacote passa pelo virtual e pela placa.
    fn pick_main(&self, lowers: impl Fn(&str) -> Vec<String>) -> Option<usize> {
        let fis = self.has_physical();
        let serve = |n: &Nic| !fis || n.kind != NicKind::Virtual;
        let taxa = |i: usize| self.all[i].rx.unwrap_or(0.0) + self.all[i].tx.unwrap_or(0.0);
        // no empate fica o que já estava, para o nome não pular na tela
        let mais = |v: Vec<usize>| {
            v.into_iter().reduce(|a, b| if taxa(b) > taxa(a) || (taxa(b) == taxa(a) && self.main == Some(b)) { b } else { a })
        };
        let acha = |nome: &str| self.all.iter().position(|n| n.name == nome && serve(n));
        for r in &self.routes {
            if let Some(i) = acha(r).or_else(|| mais(lowers(r).iter().filter_map(|l| acha(l)).collect())) {
                return Some(i);
            }
        }
        mais((0..self.all.len()).filter(|i| serve(&self.all[*i])).collect())
    }

    /// Rede Wi-Fi, sinal e endereço. Para chamar a cada segundo só com a tela de
    /// rede aberta; os endereços são relidos a cada 10 s.
    pub fn sample_details(&mut self) {
        if self.all.iter().any(|n| n.kind == NicKind::Wifi) {
            let sinal = if read_into("/proc/net/wireless", &mut self.buf) { parse_wireless(&self.buf) } else { HashMap::new() };
            let sock = wifi::Sock::open();
            for n in self.all.iter_mut().filter(|n| n.kind == NicKind::Wifi) {
                n.ssid = sock.as_ref().and_then(|s| s.ssid(&n.name));
                n.speed = sock.as_ref().and_then(|s| s.rate(&n.name));
                // fora de uma rede o kernel devolve 0, que não é medida
                n.signal = sinal.get(&n.name).copied().filter(|q| *q > 0.0);
            }
        }
        if self.addrs_t.is_none_or(|t| t.elapsed() >= SLOW) || self.main().is_some_and(|n| n.ipv4.is_none()) {
            self.addrs_t = Some(Instant::now());
            let a = ipv4_addrs();
            for n in &mut self.all {
                // placa dentro de uma ponte ou bond: o endereço está no de cima
                let master = || std::fs::read_link(format!("/sys/class/net/{}/master", n.name)).ok();
                let de_cima = || a.get(master()?.file_name()?.to_str()?).copied();
                n.ipv4 = a.get(&n.name).copied().or_else(de_cima);
            }
        }
    }
}

fn nic_kind(nic: &str) -> NicKind {
    let base = format!("/sys/class/net/{nic}");
    let tem = |f: &str| Path::new(&format!("{base}/{f}")).exists();
    if !tem("device") {
        NicKind::Virtual
    } else if tem("wireless") || tem("phy80211") {
        NicKind::Wifi
    } else if std::fs::read_to_string(format!("{base}/uevent")).is_ok_and(|u| u.lines().any(|l| l == "DEVTYPE=wwan")) {
        NicKind::Movel
    } else {
        NicKind::Cabo
    }
}

/// Adaptadores por baixo de um virtual, descendo as camadas (VLAN sobre bond…).
fn lowers(nic: &str) -> Vec<String> {
    let mut v = vec![nic.to_string()];
    let mut i = 0;
    while i < v.len() && v.len() < 32 {
        for e in std::fs::read_dir(format!("/sys/class/net/{}", v[i])).into_iter().flatten().flatten() {
            if let Some(l) = e.file_name().to_str().and_then(|n| n.strip_prefix("lower_"))
                && !v.iter().any(|x| x == l)
            {
                v.push(l.to_string());
            }
        }
        i += 1;
    }
    v.remove(0);
    v
}

/// Qualidade do sinal (0–100) por adaptador em /proc/net/wireless. O nível em
/// dBm de lá não é confiável (há driver que devolve outro número).
fn parse_wireless(txt: &str) -> HashMap<String, f64> {
    let linha = |l: &str| {
        let (nic, rest) = l.split_once(':')?;
        let q: f64 = rest.split_ascii_whitespace().nth(1)?.trim_end_matches('.').parse().ok()?;
        // o kernel usa a escala 0–70; poucos drivers antigos, 0–100
        let max = if q > 70.0 { 100.0 } else { 70.0 };
        Some((nic.trim().to_string(), (100.0 * q / max).clamp(0.0, 100.0)))
    };
    txt.lines().skip(2).filter_map(linha).collect()
}

/// Primeiro endereço IPv4 de cada adaptador.
fn ipv4_addrs() -> HashMap<String, Ipv4Addr> {
    let mut out = HashMap::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs aloca a lista e freeifaddrs a devolve uma única vez;
    // no meio, os ponteiros da lista são válidos (ifa_addr pode ser nulo).
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut p = head;
        while let Some(a) = p.as_ref() {
            p = a.ifa_next;
            if a.ifa_addr.is_null() || i32::from((*a.ifa_addr).sa_family) != libc::AF_INET {
                continue;
            }
            let nome = std::ffi::CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned();
            let sin = a.ifa_addr.cast::<libc::sockaddr_in>().read_unaligned();
            out.entry(nome).or_insert_with(|| Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
        }
        libc::freeifaddrs(head);
    }
    out
}

/// Nome da rede e velocidade do Wi-Fi pelas "wireless extensions": antigas, mas
/// não precisam de root nem de biblioteca. Onde não existem, fica sem o dado.
mod wifi {
    use super::limpa;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// `struct iwreq`: o nome e uma união de 16 bytes
    #[repr(C)]
    struct IwReq {
        name: [u8; libc::IFNAMSIZ],
        data: IwData,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct IwPoint {
        ptr: *mut u8,
        len: u16,
        flags: u16,
    }

    #[repr(C)]
    union IwData {
        point: IwPoint,
        /// `struct iw_param`: o valor são os primeiros 4 bytes
        value: u32,
        raw: [u8; 16],
    }

    pub struct Sock(OwnedFd);

    impl Sock {
        pub fn open() -> Option<Sock> {
            // SAFETY: socket só recebe inteiros; o fd novo não tem outro dono.
            unsafe {
                let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
                (fd >= 0).then(|| Sock(OwnedFd::from_raw_fd(fd)))
            }
        }

        fn ioctl(&self, req: libc::c_ulong, nic: &str, data: IwData) -> Option<IwData> {
            let mut r = IwReq { name: [0; libc::IFNAMSIZ], data };
            let n = nic.len();
            // o último byte tem que ficar 0
            r.name[..libc::IFNAMSIZ - 1].get_mut(..n)?.copy_from_slice(nic.as_bytes());
            // SAFETY: `r` tem o formato e o tamanho de iwreq, e um ponteiro
            // dentro de `data` aponta para um buffer vivo do tamanho informado.
            (unsafe { libc::ioctl(self.0.as_raw_fd(), req as _, &mut r) } == 0).then_some(r.data)
        }

        /// velocidade negociada, em bit/s
        pub fn rate(&self, nic: &str) -> Option<u64> {
            let d = self.ioctl(libc::SIOCGIWRATE as _, nic, IwData { raw: [0; 16] })?;
            // SAFETY: SIOCGIWRATE preenche `value`; qualquer padrão de bits vale.
            // O kernel usa i32, que estoura acima de 2,1 Gbit/s: lido como u32 cabe.
            let v = unsafe { d.value };
            (v > 0).then_some(u64::from(v))
        }

        pub fn ssid(&self, nic: &str) -> Option<String> {
            let mut buf = [0u8; 64];
            let d = self.ioctl(
                libc::SIOCGIWESSID as _,
                nic,
                IwData { point: IwPoint { ptr: buf.as_mut_ptr(), len: buf.len() as u16, flags: 0 } },
            )?;
            // SAFETY: SIOCGIWESSID preenche `point`.
            let p = unsafe { d.point };
            let s = buf.get(..usize::from(p.len))?;
            // alguns drivers contam o \0 do fim
            let s = limpa(String::from_utf8_lossy(s).trim_end_matches('\0'));
            (p.flags != 0 && !s.is_empty()).then_some(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rede(nics: &[(&str, NicKind)], routes: &[&str]) -> Net {
        let mut n = Net {
            all: vec![],
            main: None,
            prev_t: Instant::now(),
            routes: routes.iter().map(|s| s.to_string()).collect(),
            routes_t: None,
            addrs_t: None,
            buf: String::new(),
        };
        let kind = |x: &str| nics.iter().find(|(n, _)| *n == x).unwrap().1;
        n.update(&nics.iter().map(|(x, _)| dev(x, 0, 0)).collect::<String>(), 1.0, kind);
        n
    }

    fn dev(nic: &str, rx: u64, tx: u64) -> String {
        format!("{nic}: {rx} 0 0 0 0 0 0 0 {tx} 0 0 0 0 0 0 0\n")
    }

    fn nome(n: &Net, i: Option<usize>) -> &str {
        i.map_or("", |i| &n.all[i].name)
    }

    #[test]
    fn netdev_le_bytes_e_descartados() {
        let line = "  enp3s0: 123456  100  0 7 0 0 0 0 654321 90 0 2 0 0 0 0";
        assert_eq!(netdev_line(line), Some(Line { nic: "enp3s0", rx: 123456, tx: 654321, drops: 9 }));
        assert_eq!(netdev_line(" face |bytes    packets"), None);
    }

    #[test]
    fn uso_da_rede_compara_a_direcao_mais_cheia_com_o_link() {
        // 100 Mbit/s de download e 100 Mbit/s de upload num link de 100 Mbit/s: cheio, não 200%
        assert_eq!(link_util(12.5e6, 100e6), 100.0);
        let mut n = rede(&[("eth0", NicKind::Cabo)], &[]);
        let nic = &mut n.all[0];
        (nic.rx, nic.tx, nic.speed) = (Some(12.5e6), Some(6e6), Some(100_000_000));
        assert_eq!(nic.util(), Some(100.0));
        // no Wi-Fi a velocidade negociada não é a capacidade de verdade
        nic.kind = NicKind::Wifi;
        assert_eq!(nic.util(), None);
    }

    #[test]
    fn taxas_separadas_e_adaptador_religado() {
        let mut n = rede(&[("eth0", NicKind::Cabo)], &[]);
        assert_eq!(n.all[0].rx, None);
        assert!(!n.update(&dev("eth0", 4000, 1000), 2.0, |_| NicKind::Cabo));
        assert_eq!((n.all[0].rx, n.all[0].tx), (Some(2000.0), Some(500.0)));
        // contador zerado: sem valor, e não 0 nem um pico
        n.update(&dev("eth0", 10, 2000), 1.0, |_| NicKind::Cabo);
        assert_eq!((n.all[0].rx, n.all[0].tx), (None, Some(1000.0)));
        assert!(n.update("", 1.0, |_| NicKind::Cabo));
        assert!(n.all.is_empty());
    }

    #[test]
    fn principal_e_o_da_rota_padrao_mesmo_com_outro_mais_ocupado() {
        use NicKind::*;
        let nics = [("docker0", Virtual), ("eth0", Cabo), ("wlan0", Wifi), ("br0", Virtual), ("tun0", Virtual)];
        let mut n = rede(&nics, &["wlan0"]);
        let kind = |x: &str| nics.iter().find(|(n, _)| *n == x).unwrap().1;
        let txt = [("docker0", 9000), ("eth0", 500), ("wlan0", 10), ("br0", 500), ("tun0", 500)].map(|(x, r)| dev(x, r, 0)).concat();
        n.update(&txt, 1.0, kind);
        assert_eq!(nome(&n, n.pick_main(|_| vec![])), "wlan0");
        // rota pela ponte: conta a placa que está nela, uma vez só
        n.routes = vec!["br0".into()];
        assert_eq!(nome(&n, n.pick_main(|_| vec!["eth0".into()])), "eth0");
        // rota pela VPN, que não diz por onde passa: vale a próxima rota
        n.routes = vec!["tun0".into(), "wlan0".into()];
        assert_eq!(nome(&n, n.pick_main(|_| vec![])), "wlan0");
        // sem rota: o físico mais ocupado (o docker0 não entra)
        n.routes.clear();
        assert_eq!(nome(&n, n.pick_main(|_| vec![])), "eth0");
        // container: só há virtuais
        let c = rede(&[("eth0", Virtual)], &["eth0"]);
        assert_eq!(nome(&c, c.pick_main(|_| vec![])), "eth0");
    }

    #[test]
    fn rota_padrao_pela_menor_metrica() {
        let txt = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                   wlan0\t00000000\t0100A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
                   eth0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
                   wlan0\t0000A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(default_routes(txt), ["eth0", "wlan0"]);
        assert!(default_routes("").is_empty());
    }

    #[test]
    fn sinal_do_wifi_em_porcento() {
        let txt = "Inter-| sta-|   Quality        |   Discarded packets               | Missed | WE\n \
                   face | tus | link level noise |  nwid  crypt   frag  retry   misc | beacon | 22\n\
                   wlp0s26u1u1: 0000   63.   38.    0.       0      0      0      0      0        0\n";
        assert_eq!(parse_wireless(txt).get("wlp0s26u1u1"), Some(&90.0));
    }
}
