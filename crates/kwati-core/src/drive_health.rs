//! Storage device health telemetry (CrystalDiskInfo-style SMART / NVMe inspection)
//! and on-demand throughput/IOPS benchmarking (CrystalDiskMark 8-style).
//!
//! All inspection and benchmark routines perform blocking I/O and MUST be invoked off the UI
//! thread (prefer a dedicated worker thread for benchmarks so shared executors stay responsive).

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::format::format_size;
use crate::properties::{format_count_pt, inspect_mount_properties};

const BLOCK_ALIGN: usize = 4096;
const SEQ_BLOCK_BYTES: usize = 1024 * 1024; // 1 MiB
const RND_BLOCK_BYTES: usize = 4096; // 4 KiB
const MIN_FREE_HEADROOM_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB safety margin
const SEQ_PASS_TIME_CAP: Duration = Duration::from_secs(6);
const RND_PASS_DURATION: Duration = Duration::from_millis(1500);
const BENCH_THREADS: usize = 4;

static BENCH_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Overall health verdict for a physical storage device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveHealthStatus {
    Good,
    Caution,
    Bad,
    Unavailable,
}

impl DriveHealthStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Good => "Saudável",
            Self::Caution => "Atenção",
            Self::Bad => "Crítico",
            Self::Unavailable => "Indisponível",
        }
    }
}

/// Per-attribute health classification for SMART table rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartAttrStatus {
    Ok,
    Warning,
    Failing,
}

/// One row in the SMART / NVMe health attributes table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartAttribute {
    /// Hex attribute ID for ATA (e.g. `"05"`, `"C2"`) or `"NVMe"` / `"SMART"`.
    pub id_hex: String,
    pub name: String,
    pub current: Option<i32>,
    pub worst: Option<i32>,
    pub threshold: Option<i32>,
    pub raw_display: String,
    pub status: SmartAttrStatus,
}

/// Complete CrystalDiskInfo-style health snapshot for a physical storage drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveHealthReport {
    pub status: DriveHealthStatus,
    pub status_reason: String,
    /// Remaining drive life / health percentage (`0..=100`), when reported by NVMe or SSD SMART.
    pub health_percent: Option<u8>,
    pub temperature_c: Option<i32>,
    pub warning_temp_c: Option<i32>,
    pub critical_temp_c: Option<i32>,
    pub power_on_hours: Option<u64>,
    pub power_cycles: Option<u64>,
    pub total_read_bytes: Option<u64>,
    pub total_written_bytes: Option<u64>,
    pub available_spare_percent: Option<u8>,
    pub spare_threshold_percent: Option<u8>,
    pub bad_sectors: Option<u64>,
    pub media_errors: Option<u64>,
    pub unsafe_shutdowns: Option<u64>,
    pub selftest_status: Option<String>,
    pub protocol: Option<String>,
    pub firmware: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub disk_kind: Option<String>,
    pub rotation_rate: Option<u32>,
    pub attributes: Vec<SmartAttribute>,
    pub source: String,
}

impl DriveHealthReport {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            status: DriveHealthStatus::Unavailable,
            status_reason: reason.into(),
            health_percent: None,
            temperature_c: None,
            warning_temp_c: None,
            critical_temp_c: None,
            power_on_hours: None,
            power_cycles: None,
            total_read_bytes: None,
            total_written_bytes: None,
            available_spare_percent: None,
            spare_threshold_percent: None,
            bad_sectors: None,
            media_errors: None,
            unsafe_shutdowns: None,
            selftest_status: None,
            protocol: None,
            firmware: None,
            model: None,
            serial: None,
            disk_kind: None,
            rotation_rate: None,
            attributes: Vec::new(),
            source: String::new(),
        }
    }

    /// Formats power-on hours as `"24.375 h (1.015 dias)"` when `>= 24 h`.
    pub fn power_on_display(&self) -> Option<String> {
        let hours = self.power_on_hours?;
        if hours >= 24 {
            let days = hours / 24;
            Some(format!(
                "{} h ({} dias)",
                format_count_pt(hours),
                format_count_pt(days)
            ))
        } else {
            Some(format!("{} h", format_count_pt(hours)))
        }
    }
}

/// Selectable test-file size presets for the CrystalDiskMark-style benchmark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BenchmarkSize {
    MiB64,
    #[default]
    MiB256,
    GiB1,
}

impl BenchmarkSize {
    pub const ALL: [Self; 3] = [Self::MiB64, Self::MiB256, Self::GiB1];

    pub const fn bytes(self) -> u64 {
        match self {
            Self::MiB64 => 64 * 1024 * 1024,
            Self::MiB256 => 256 * 1024 * 1024,
            Self::GiB1 => 1024 * 1024 * 1024,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::MiB64 => "64 MiB",
            Self::MiB256 => "256 MiB",
            Self::GiB1 => "1 GiB",
        }
    }
}

/// CrystalDiskMark 8-style workload profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BenchmarkRowKind {
    Seq1MQ4T4,
    Seq1MQ1T1,
    Rnd4KQ4T4,
    Rnd4KQ1T1,
}

impl BenchmarkRowKind {
    pub const ALL: [Self; 4] = [
        Self::Seq1MQ4T4,
        Self::Seq1MQ1T1,
        Self::Rnd4KQ4T4,
        Self::Rnd4KQ1T1,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::Seq1MQ4T4 => "SEQ1M Q4T4",
            Self::Seq1MQ1T1 => "SEQ1M Q1T1",
            Self::Rnd4KQ4T4 => "RND4K Q4T4",
            Self::Rnd4KQ1T1 => "RND4K Q1T1",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::Seq1MQ4T4 => "Sequencial 1 MiB · 4 threads",
            Self::Seq1MQ1T1 => "Sequencial 1 MiB · 1 thread",
            Self::Rnd4KQ4T4 => "Aleatório 4 KiB · 4 threads",
            Self::Rnd4KQ1T1 => "Aleatório 4 KiB · 1 thread",
        }
    }

    pub const fn is_random_4k(self) -> bool {
        matches!(self, Self::Rnd4KQ4T4 | Self::Rnd4KQ1T1)
    }
}

/// Measured read and write throughput/IOPS for a single benchmark profile.
#[derive(Debug, Clone, PartialEq)]
pub struct BenchmarkRowResult {
    pub kind: BenchmarkRowKind,
    pub read_mb_s: Option<f64>,
    pub write_mb_s: Option<f64>,
    pub read_iops: Option<f64>,
    pub write_iops: Option<f64>,
}

impl BenchmarkRowResult {
    pub fn empty(kind: BenchmarkRowKind) -> Self {
        Self {
            kind,
            read_mb_s: None,
            write_mb_s: None,
            read_iops: None,
            write_iops: None,
        }
    }
}

/// Live progress snapshot emitted during a benchmark run.
#[derive(Debug, Clone, PartialEq)]
pub struct BenchmarkProgress {
    pub completed_steps: usize,
    pub total_steps: usize,
    pub current_label: String,
    pub rows: Vec<BenchmarkRowResult>,
    pub direct_io: bool,
}

/// Final benchmark report after all 4 read/write workloads finish.
#[derive(Debug, Clone, PartialEq)]
pub struct BenchmarkReport {
    pub size: BenchmarkSize,
    pub rows: Vec<BenchmarkRowResult>,
    pub direct_io: bool,
    pub elapsed: Duration,
    pub target_dir: PathBuf,
}

/// Formats throughput in MB/s with Brazilian decimal comma (e.g. `3.412,5 MB/s`).
pub fn format_mb_s(mb_s: f64) -> String {
    if !mb_s.is_finite() || mb_s < 0.0 {
        return "—".to_string();
    }
    let rounded = (mb_s * 10.0).round() as u64;
    let whole = rounded / 10;
    let frac = rounded % 10;
    format!("{},{frac} MB/s", format_count_pt(whole))
}

/// Formats IOPS cleanly (e.g. `42.310 IOPS` or `128 IOPS`).
pub fn format_iops(iops: f64) -> String {
    if !iops.is_finite() || iops < 0.0 {
        return "—".to_string();
    }
    format!("{} IOPS", format_count_pt(iops.round() as u64))
}

/// Formats a temperature in Celsius (e.g. `"44 °C"`).
pub fn format_temp_c(temp_c: i32) -> String {
    format!("{temp_c} °C")
}

/// Inspects SMART / NVMe health telemetry for the physical drive backing `mount_point` or `device`.
pub fn inspect_drive_health(mount_point: Option<&Path>, device: Option<&str>) -> DriveHealthReport {
    #[cfg(target_os = "linux")]
    {
        linux::inspect_drive_health(mount_point, device)
    }
    #[cfg(windows)]
    {
        windows_health::inspect_drive_health(mount_point, device)
    }
    #[cfg(target_os = "macos")]
    {
        macos_health::inspect_drive_health(mount_point, device)
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = (mount_point, device);
        DriveHealthReport::unavailable("Leitura de saúde SMART não suportada nesta plataforma.")
    }
}

/// Resolves Linux slave block device paths under `/sys/class/block/<kname>/slaves` (for LVM/LUKS/RAID)
/// down to the underlying physical partition/disk `/dev/<name>` nodes.
#[cfg(target_os = "linux")]
pub(crate) fn resolve_linux_backing_devices(device: &str) -> Vec<PathBuf> {
    use std::collections::HashSet;

    let canon = fs::canonicalize(device).unwrap_or_else(|_| PathBuf::from(device));
    let Some(start_name) = canon.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return Vec::new();
    };

    let mut stack = vec![start_name];
    let mut visited = HashSet::new();
    let mut leaves = Vec::new();

    while let Some(kname) = stack.pop() {
        if !visited.insert(kname.clone()) || visited.len() > 32 {
            continue;
        }
        let slaves_dir = Path::new("/sys/class/block").join(&kname).join("slaves");
        let mut found_slave = false;
        if let Ok(entries) = fs::read_dir(&slaves_dir) {
            for entry in entries.flatten() {
                let slave_name = entry.file_name().to_string_lossy().into_owned();
                if !slave_name.is_empty() {
                    found_slave = true;
                    stack.push(slave_name);
                }
            }
        }
        if !found_slave {
            leaves.push(PathBuf::from("/dev").join(kname));
        }
    }

    leaves
}

/// Formats a SMART self-test status token into Portuguese.
fn translate_selftest_status(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let translated = match trimmed.to_ascii_lowercase().as_str() {
        "success" | "passed" | "completed without error" => "Aprovado",
        "inprogress" | "in_progress" => "Em andamento",
        "aborted" => "Interrompido",
        "interrupted" => "Interrompido pelo host",
        "fatal" => "Erro fatal",
        "error_unknown" => "Falha desconhecida",
        "error_electrical" => "Falha elétrica",
        "error_servo" => "Falha mecânica (servo)",
        "error_read" => "Falha de leitura",
        "error_handling" => "Falha por dano físico",
        _ => return Some(trimmed.to_string()),
    };
    Some(translated.to_string())
}

fn kelvin_to_celsius(kelvin: f64) -> Option<i32> {
    if !kelvin.is_finite() || !(150.0..=500.0).contains(&kelvin) {
        return None;
    }
    Some((kelvin - 273.15).round() as i32)
}

fn pretty_ata_attr_name(id: u8, raw_name: &str, is_ssd: bool) -> String {
    match id {
        1 => "Raw Read Error Rate".into(),
        3 => "Spin-Up Time".into(),
        4 => "Start/Stop Count".into(),
        5 => "Reallocated Sectors Count".into(),
        7 => "Seek Error Rate".into(),
        9 => "Power-On Hours".into(),
        10 => "Spin Retry Count".into(),
        12 => "Power Cycle Count".into(),
        170 => "Available Reserved Space".into(),
        171 => "Program Fail Count".into(),
        172 => "Erase Fail Count".into(),
        173 => "Wear Leveling Count".into(),
        174 => "Unexpected Power Loss".into(),
        177 => "Wear Leveling Count".into(),
        181 => "Program Fail Count (Total)".into(),
        182 => "Erase Fail Count (Total)".into(),
        184 => "End-to-End Error".into(),
        187 => "Reported Uncorrectable Errors".into(),
        188 => "Command Timeout".into(),
        189 => "High Fly Writes".into(),
        190 => "Airflow Temperature".into(),
        191 => "G-Sense Error Rate".into(),
        192 => "Power-Off Retract Count".into(),
        193 => "Load/Unload Cycle Count".into(),
        194 => "Temperature".into(),
        196 => "Reallocation Event Count".into(),
        197 => "Current Pending Sector Count".into(),
        198 => "Uncorrectable Sector Count".into(),
        199 => "UltraDMA CRC Error Count".into(),
        202 => "Percent Lifetime Used".into(),
        231 if is_ssd => "SSD Life Left".into(),
        231 => "Temperature".into(),
        232 => "Available Reserved Space".into(),
        233 if is_ssd => "Media Wearout Indicator".into(),
        241 => "Total Host Writes".into(),
        242 => "Total Host Reads".into(),
        _ => {
            if raw_name.is_empty() {
                format!("Attribute {id}")
            } else {
                raw_name.replace('-', " ")
            }
        }
    }
}

fn format_ata_pretty(id: u8, value: i32, pretty: i64, pretty_unit: i32, is_ssd: bool) -> String {
    // Kingston and other SATA SSDs expose SSD Life Left on attribute 0xE7 (231); libatasmart
    // misclassifies unit 4 (millikelvin) from older Seagate HDD definitions.
    if is_ssd && id == 231 && (0..=100).contains(&value) {
        return format!("{value}%");
    }
    match pretty_unit {
        2 if pretty >= 0 => {
            let hours = (pretty as u64) / 3_600_000;
            if hours > 0 {
                format!("{} h", format_count_pt(hours))
            } else {
                format!("{} ms", format_count_pt(pretty as u64))
            }
        }
        3 if pretty >= 0 => format!("{} setores", format_count_pt(pretty as u64)),
        4 if pretty > 0 => kelvin_to_celsius(pretty as f64 / 1000.0)
            .map(format_temp_c)
            .unwrap_or_else(|| pretty.to_string()),
        _ if pretty >= 0 => format_count_pt(pretty as u64),
        _ => pretty.to_string(),
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::collections::HashMap;
    use zbus::blocking::fdo::ObjectManagerProxy;
    use zbus::blocking::Connection;
    use zbus::fdo::ManagedObjects;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const UDISKS2_SERVICE: &str = "org.freedesktop.UDisks2";
    const UDISKS2_PATH: &str = "/org/freedesktop/UDisks2";
    const IFACE_BLOCK: &str = "org.freedesktop.UDisks2.Block";
    const IFACE_FS: &str = "org.freedesktop.UDisks2.Filesystem";
    const IFACE_DRIVE: &str = "org.freedesktop.UDisks2.Drive";
    const IFACE_ATA: &str = "org.freedesktop.UDisks2.Drive.Ata";
    const IFACE_NVME: &str = "org.freedesktop.UDisks2.NVMe.Controller";

    type AtaAttrTuple = (
        u8,
        String,
        u16,
        i32,
        i32,
        i32,
        i64,
        i32,
        HashMap<String, OwnedValue>,
    );

    fn prop_str(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
        let s = props
            .get(key)
            .and_then(|v| <&str>::try_from(v).ok())?
            .trim();
        (!s.is_empty()).then(|| s.to_string())
    }

    fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> bool {
        props
            .get(key)
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false)
    }

    fn prop_i32(props: &HashMap<String, OwnedValue>, key: &str) -> Option<i32> {
        props.get(key).and_then(|v| i32::try_from(v).ok())
    }

    fn prop_i64(props: &HashMap<String, OwnedValue>, key: &str) -> Option<i64> {
        props.get(key).and_then(|v| i64::try_from(v).ok())
    }

    fn prop_u16(props: &HashMap<String, OwnedValue>, key: &str) -> Option<u16> {
        props.get(key).and_then(|v| u16::try_from(v).ok())
    }

    fn prop_u64(props: &HashMap<String, OwnedValue>, key: &str) -> Option<u64> {
        props.get(key).and_then(|v| u64::try_from(v).ok())
    }

    fn prop_f64(props: &HashMap<String, OwnedValue>, key: &str) -> Option<f64> {
        props.get(key).and_then(|v| f64::try_from(v).ok())
    }

    fn prop_u8(props: &HashMap<String, OwnedValue>, key: &str) -> Option<u8> {
        props.get(key).and_then(|v| u8::try_from(v).ok())
    }

    fn prop_u32(props: &HashMap<String, OwnedValue>, key: &str) -> Option<u32> {
        props.get(key).and_then(|v| u32::try_from(v).ok())
    }

    fn prop_str_vec(props: &HashMap<String, OwnedValue>, key: &str) -> Vec<String> {
        props
            .get(key)
            .and_then(|v| Vec::<String>::try_from(v.clone()).ok())
            .unwrap_or_default()
    }

    fn decode_cstr(bytes: &[u8]) -> String {
        let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(bytes);
        String::from_utf8_lossy(trimmed).into_owned()
    }

    fn find_drive_object_path(
        objects: &ManagedObjects,
        mount_point: Option<&Path>,
        device: Option<&str>,
    ) -> Option<OwnedObjectPath> {
        let target_mp_canon =
            mount_point.map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        let mut candidate_devs: Vec<PathBuf> = Vec::new();
        if let Some(d) = device {
            let canon = fs::canonicalize(d).unwrap_or_else(|_| PathBuf::from(d));
            candidate_devs.push(canon);
            for backing in resolve_linux_backing_devices(d) {
                let b_canon = fs::canonicalize(&backing).unwrap_or(backing);
                if !candidate_devs.contains(&b_canon) {
                    candidate_devs.push(b_canon);
                }
            }
        }

        // First find the matching block device (prefer mount point, then device path).
        let mut matched_block: Option<&HashMap<String, OwnedValue>> = None;
        for ifaces in objects.values() {
            let Some(block_props) = ifaces.get(IFACE_BLOCK) else {
                continue;
            };
            let matches_mp = if let (Some(mp_canon), Some(fs_props)) =
                (&target_mp_canon, ifaces.get(IFACE_FS))
            {
                fs_props
                    .get("MountPoints")
                    .and_then(|v| Vec::<Vec<u8>>::try_from(v.clone()).ok())
                    .is_some_and(|mps| {
                        mps.iter().any(|raw| {
                            let s = decode_cstr(raw);
                            let p = Path::new(&s);
                            p == mp_canon.as_path()
                                || fs::canonicalize(p).ok().as_deref() == Some(mp_canon.as_path())
                        })
                    })
            } else {
                false
            };

            let block_dev_canon = block_props
                .get("Device")
                .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())
                .map(|b| decode_cstr(&b))
                .map(|s| fs::canonicalize(&s).unwrap_or_else(|_| PathBuf::from(s)));

            let matches_dev = block_dev_canon
                .as_ref()
                .is_some_and(|bd| candidate_devs.iter().any(|c| c == bd));

            if matches_mp {
                matched_block = Some(block_props);
                break;
            }
            if matches_dev && matched_block.is_none() {
                matched_block = Some(block_props);
            }
        }

        let block_props = matched_block?;
        if let Some(drive_path) = block_props
            .get("Drive")
            .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
        {
            if drive_path.as_str() != "/" {
                return Some(drive_path);
            }
        }

        // Mapped devices (LVM/LUKS/RAID) expose `Drive = "/"`. Resolve their sysfs slaves to find
        // the physical block device in UDisks2.
        let dev_str = block_props
            .get("Device")
            .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())
            .map(|b| decode_cstr(&b))?;
        let backing_devs = resolve_linux_backing_devices(&dev_str);
        for backing in backing_devs {
            let backing_canon = fs::canonicalize(&backing).unwrap_or(backing);
            for ifaces in objects.values() {
                let Some(bp) = ifaces.get(IFACE_BLOCK) else {
                    continue;
                };
                let Some(bd) = bp
                    .get("Device")
                    .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())
                    .map(|b| decode_cstr(&b))
                else {
                    continue;
                };
                let bd_canon = fs::canonicalize(&bd).unwrap_or_else(|_| PathBuf::from(bd));
                if bd_canon == backing_canon {
                    if let Some(drive_path) = bp
                        .get("Drive")
                        .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
                    {
                        if drive_path.as_str() != "/" {
                            return Some(drive_path);
                        }
                    }
                }
            }
        }

        None
    }

    pub fn inspect_drive_health(
        mount_point: Option<&Path>,
        device: Option<&str>,
    ) -> DriveHealthReport {
        // Resolve device from mount point if caller didn't supply one.
        let resolved_device = device.map(str::to_string).or_else(|| {
            mount_point
                .and_then(inspect_mount_properties)
                .map(|m| m.mounted_from)
                .filter(|s| !s.is_empty())
        });

        let Ok(conn) = Connection::system() else {
            return DriveHealthReport::unavailable(
                "Não foi possível conectar ao barramento D-Bus do sistema (UDisks2).",
            );
        };
        let Ok(manager) = ObjectManagerProxy::builder(&conn)
            .destination(UDISKS2_SERVICE)
            .and_then(|b| b.path(UDISKS2_PATH))
            .and_then(|b| b.build())
        else {
            return DriveHealthReport::unavailable("Serviço UDisks2 indisponível neste sistema.");
        };
        let Ok(objects) = manager.get_managed_objects() else {
            return DriveHealthReport::unavailable(
                "Não foi possível consultar dispositivos no UDisks2.",
            );
        };

        let Some(drive_path) =
            find_drive_object_path(&objects, mount_point, resolved_device.as_deref())
        else {
            return DriveHealthReport::unavailable(
                "Não foi possível associar este volume a um disco físico para leitura SMART.",
            );
        };
        let Some(drive_ifaces) = objects.get(&drive_path) else {
            return DriveHealthReport::unavailable("Disco físico não encontrado no UDisks2.");
        };

        let mut report = DriveHealthReport::unavailable(
            "SMART não suportado ou indisponível para este dispositivo.",
        );

        if let Some(drive_props) = drive_ifaces.get(IFACE_DRIVE) {
            let vendor = prop_str(drive_props, "Vendor");
            let model = prop_str(drive_props, "Model");
            report.model = match (vendor.as_deref(), model.as_deref()) {
                (Some(v), Some(m))
                    if !m.to_ascii_lowercase().starts_with(&v.to_ascii_lowercase()) =>
                {
                    Some(format!("{v} {m}"))
                }
                (_, Some(m)) => Some(m.to_string()),
                (Some(v), None) => Some(v.to_string()),
                (None, None) => None,
            };
            report.serial = prop_str(drive_props, "Serial");
            report.firmware = prop_str(drive_props, "Revision");
            report.protocol =
                prop_str(drive_props, "ConnectionBus").map(|b| b.to_ascii_uppercase());
            if let Some(rpm) = prop_i32(drive_props, "RotationRate") {
                if rpm == 0 {
                    report.disk_kind = Some("SSD".to_string());
                } else if rpm > 1 {
                    report.rotation_rate = Some(rpm as u32);
                    report.disk_kind = Some("HDD".to_string());
                }
            }
        }

        if let Some(nvme_props) = drive_ifaces.get(IFACE_NVME) {
            populate_nvme_health(&conn, &drive_path, nvme_props, &mut report);
            return report;
        }

        if let Some(ata_props) = drive_ifaces.get(IFACE_ATA) {
            populate_ata_health(&conn, &drive_path, ata_props, &mut report);
            return report;
        }

        report
    }

    fn populate_nvme_health(
        conn: &Connection,
        drive_path: &OwnedObjectPath,
        nvme_props: &HashMap<String, OwnedValue>,
        report: &mut DriveHealthReport,
    ) {
        report.source = "UDisks2 NVMe".to_string();
        if report.disk_kind.is_none() || report.disk_kind.as_deref() == Some("SSD") {
            report.disk_kind = Some("SSD NVMe".to_string());
        }
        report.protocol = match prop_str(nvme_props, "NVMeRevision") {
            Some(rev) => Some(format!("NVMe {rev}")),
            None => Some("NVMe".to_string()),
        };
        report.temperature_c =
            prop_u16(nvme_props, "SmartTemperature").and_then(|k| kelvin_to_celsius(f64::from(k)));
        report.power_on_hours = prop_u64(nvme_props, "SmartPowerOnHours");
        report.selftest_status =
            prop_str(nvme_props, "SmartSelftestStatus").and_then(|s| translate_selftest_status(&s));

        let critical_warnings = prop_str_vec(nvme_props, "SmartCriticalWarning");

        let options: HashMap<&str, Value<'_>> = HashMap::new();
        let attrs_map: HashMap<String, OwnedValue> = conn
            .call_method(
                Some(UDISKS2_SERVICE),
                drive_path.as_ref(),
                Some(IFACE_NVME),
                "SmartGetAttributes",
                &(options,),
            )
            .ok()
            .and_then(|reply| reply.body().deserialize().ok())
            .unwrap_or_default();

        let percent_used = prop_u8(&attrs_map, "percent_used");
        let avail_spare = prop_u8(&attrs_map, "avail_spare");
        let spare_thresh = prop_u8(&attrs_map, "spare_thresh");
        let total_read = prop_u64(&attrs_map, "total_data_read");
        let total_written = prop_u64(&attrs_map, "total_data_written");
        let power_cycles = prop_u64(&attrs_map, "power_cycles");
        let unsafe_shutdowns = prop_u64(&attrs_map, "unsafe_shutdowns");
        let media_errors = prop_u64(&attrs_map, "media_errors");
        let err_log_entries = prop_u64(&attrs_map, "num_err_log_entries");
        let ctrl_busy_min = prop_u64(&attrs_map, "ctrl_busy_time");
        let warn_temp_time = prop_u32(&attrs_map, "warning_temp_time");
        let crit_temp_time = prop_u32(&attrs_map, "critical_temp_time");
        let wctemp = prop_u16(&attrs_map, "wctemp").and_then(|k| kelvin_to_celsius(f64::from(k)));
        let cctemp = prop_u16(&attrs_map, "cctemp").and_then(|k| kelvin_to_celsius(f64::from(k)));

        report.health_percent = percent_used.map(|u| 100u8.saturating_sub(u));
        report.available_spare_percent = avail_spare;
        report.spare_threshold_percent = spare_thresh;
        report.total_read_bytes = total_read;
        report.total_written_bytes = total_written;
        report.power_cycles = power_cycles;
        report.unsafe_shutdowns = unsafe_shutdowns;
        report.media_errors = media_errors;
        report.warning_temp_c = wctemp.or(Some(70));
        report.critical_temp_c = cctemp.or(Some(80));

        // Classify overall health status (CrystalDiskInfo-like rules)
        let spare_low = match (avail_spare, spare_thresh) {
            (Some(sp), Some(th)) if th > 0 => sp < th,
            _ => false,
        };
        let crit_temp = match (report.temperature_c, report.critical_temp_c) {
            (Some(t), Some(c)) => t >= c,
            _ => false,
        };
        let warn_temp = match (report.temperature_c, report.warning_temp_c) {
            (Some(t), Some(w)) => t >= w,
            _ => false,
        };

        if !critical_warnings.is_empty()
            || spare_low
            || percent_used.is_some_and(|u| u >= 100)
            || crit_temp
        {
            report.status = DriveHealthStatus::Bad;
            if !critical_warnings.is_empty() {
                report.status_reason =
                    format!("Aviso crítico NVMe: {}", critical_warnings.join(", "));
            } else if spare_low {
                report.status_reason = "Reserva disponível abaixo do limiar crítico.".to_string();
            } else if crit_temp {
                report.status_reason = "Temperatura em nível crítico.".to_string();
            } else {
                report.status_reason = "Vida útil estimada do SSD atingiu o limite.".to_string();
            }
        } else if media_errors.is_some_and(|m| m > 0)
            || percent_used.is_some_and(|u| u >= 90)
            || warn_temp
        {
            report.status = DriveHealthStatus::Caution;
            if let Some(m) = media_errors.filter(|&m| m > 0) {
                report.status_reason = format!(
                    "{} erro(s) de mídia e integridade de dados.",
                    format_count_pt(m)
                );
            } else if warn_temp {
                report.status_reason = "Temperatura acima do limiar recomendado.".to_string();
            } else {
                report.status_reason = "Desgaste elevado do SSD (vida útil ≤ 10%).".to_string();
            }
        } else {
            report.status = DriveHealthStatus::Good;
            report.status_reason = match report.health_percent {
                Some(pct) => format!("Sem avisos críticos · {pct}% de vida útil restante"),
                None => "Sem avisos críticos reportados pelo controlador NVMe.".to_string(),
            };
        }

        // Populate CrystalDiskInfo-style NVMe SMART log rows
        let mut rows = Vec::new();
        rows.push(SmartAttribute {
            id_hex: "01".into(),
            name: "Aviso crítico".into(),
            current: None,
            worst: None,
            threshold: None,
            raw_display: if critical_warnings.is_empty() {
                "Nenhum (0x00)".into()
            } else {
                critical_warnings.join(", ")
            },
            status: if critical_warnings.is_empty() {
                SmartAttrStatus::Ok
            } else {
                SmartAttrStatus::Failing
            },
        });
        if let Some(t) = report.temperature_c {
            let st = if crit_temp {
                SmartAttrStatus::Failing
            } else if warn_temp {
                SmartAttrStatus::Warning
            } else {
                SmartAttrStatus::Ok
            };
            rows.push(SmartAttribute {
                id_hex: "02".into(),
                name: "Temperatura composta".into(),
                current: None,
                worst: None,
                threshold: report.warning_temp_c,
                raw_display: format_temp_c(t),
                status: st,
            });
        }
        if let Some(sp) = avail_spare {
            rows.push(SmartAttribute {
                id_hex: "03".into(),
                name: "Reserva disponível".into(),
                current: Some(i32::from(sp)),
                worst: None,
                threshold: spare_thresh.map(i32::from),
                raw_display: format!("{sp}%"),
                status: if spare_low {
                    SmartAttrStatus::Failing
                } else {
                    SmartAttrStatus::Ok
                },
            });
        }
        if let Some(used) = percent_used {
            rows.push(SmartAttribute {
                id_hex: "05".into(),
                name: "Porcentagem utilizada (desgaste)".into(),
                current: Some(i32::from(100u8.saturating_sub(used))),
                worst: None,
                threshold: None,
                raw_display: format!("{used}%"),
                status: if used >= 100 {
                    SmartAttrStatus::Failing
                } else if used >= 90 {
                    SmartAttrStatus::Warning
                } else {
                    SmartAttrStatus::Ok
                },
            });
        }
        if let Some(read) = total_read {
            rows.push(SmartAttribute {
                id_hex: "06".into(),
                name: "Total de dados lidos".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format_size(Some(read)),
                status: SmartAttrStatus::Ok,
            });
        }
        if let Some(written) = total_written {
            rows.push(SmartAttribute {
                id_hex: "07".into(),
                name: "Total de dados escritos".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format_size(Some(written)),
                status: SmartAttrStatus::Ok,
            });
        }
        if let Some(busy) = ctrl_busy_min {
            rows.push(SmartAttribute {
                id_hex: "0A".into(),
                name: "Tempo ocupado do controlador".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format!("{} min", format_count_pt(busy)),
                status: SmartAttrStatus::Ok,
            });
        }
        if let Some(cycles) = power_cycles {
            rows.push(SmartAttribute {
                id_hex: "0B".into(),
                name: "Ciclos de energia".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format_count_pt(cycles),
                status: SmartAttrStatus::Ok,
            });
        }
        if let Some(hours) = report.power_on_hours {
            rows.push(SmartAttribute {
                id_hex: "0C".into(),
                name: "Horas ligado".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format!("{} h", format_count_pt(hours)),
                status: SmartAttrStatus::Ok,
            });
        }
        if let Some(unsafe_sd) = unsafe_shutdowns {
            rows.push(SmartAttribute {
                id_hex: "0D".into(),
                name: "Desligamentos inseguros".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format_count_pt(unsafe_sd),
                status: SmartAttrStatus::Ok,
            });
        }
        if let Some(media) = media_errors {
            rows.push(SmartAttribute {
                id_hex: "0E".into(),
                name: "Erros de mídia e integridade".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format_count_pt(media),
                status: if media > 0 {
                    SmartAttrStatus::Warning
                } else {
                    SmartAttrStatus::Ok
                },
            });
        }
        if let Some(errs) = err_log_entries {
            rows.push(SmartAttribute {
                id_hex: "0F".into(),
                name: "Entradas no log de erros".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format_count_pt(errs),
                status: SmartAttrStatus::Ok,
            });
        }
        if let Some(wt) = warn_temp_time {
            rows.push(SmartAttribute {
                id_hex: "10".into(),
                name: "Tempo em temperatura de aviso".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format!("{} min", format_count_pt(u64::from(wt))),
                status: if wt > 0 {
                    SmartAttrStatus::Warning
                } else {
                    SmartAttrStatus::Ok
                },
            });
        }
        if let Some(ct) = crit_temp_time {
            rows.push(SmartAttribute {
                id_hex: "11".into(),
                name: "Tempo em temperatura crítica".into(),
                current: None,
                worst: None,
                threshold: None,
                raw_display: format!("{} min", format_count_pt(u64::from(ct))),
                status: if ct > 0 {
                    SmartAttrStatus::Failing
                } else {
                    SmartAttrStatus::Ok
                },
            });
        }
        report.attributes = rows;
    }

    fn populate_ata_health(
        conn: &Connection,
        drive_path: &OwnedObjectPath,
        ata_props: &HashMap<String, OwnedValue>,
        report: &mut DriveHealthReport,
    ) {
        let supported = prop_bool(ata_props, "SmartSupported");
        let enabled = prop_bool(ata_props, "SmartEnabled");
        if report.protocol.is_none() {
            report.protocol = Some("SATA / ATA".to_string());
        }
        if !supported {
            report.status = DriveHealthStatus::Unavailable;
            report.status_reason = "SMART não é suportado por este disco ATA.".to_string();
            return;
        }
        if !enabled {
            report.status = DriveHealthStatus::Unavailable;
            report.status_reason = "SMART está desativado neste disco.".to_string();
            return;
        }

        report.source = "UDisks2 SMART (ATA)".to_string();
        let is_ssd = report.disk_kind.as_deref() == Some("SSD");
        let smart_failing = prop_bool(ata_props, "SmartFailing");
        let attrs_failing = prop_i32(ata_props, "SmartNumAttributesFailing").unwrap_or(0);
        let bad_sectors = prop_i64(ata_props, "SmartNumBadSectors")
            .filter(|&n| n >= 0)
            .map(|n| n as u64);

        report.temperature_c = prop_f64(ata_props, "SmartTemperature").and_then(kelvin_to_celsius);
        report.warning_temp_c = Some(55);
        report.critical_temp_c = Some(70);
        report.power_on_hours = prop_u64(ata_props, "SmartPowerOnSeconds")
            .filter(|&s| s > 0)
            .map(|s| s / 3600);
        report.bad_sectors = bad_sectors;
        report.selftest_status =
            prop_str(ata_props, "SmartSelftestStatus").and_then(|s| translate_selftest_status(&s));

        let options: HashMap<&str, Value<'_>> = HashMap::new();
        let raw_attrs: Vec<AtaAttrTuple> = conn
            .call_method(
                Some(UDISKS2_SERVICE),
                drive_path.as_ref(),
                Some(IFACE_ATA),
                "SmartGetAttributes",
                &(options,),
            )
            .ok()
            .and_then(|reply| reply.body().deserialize().ok())
            .unwrap_or_default();

        let mut caution_attr_name: Option<String> = None;
        let mut parsed_attrs = Vec::with_capacity(raw_attrs.len());

        for (id, raw_name, _flags, value, worst, threshold, pretty, pretty_unit, _expansion) in
            raw_attrs
        {
            if id == 12 && pretty >= 0 {
                report.power_cycles = Some(pretty as u64);
            }
            if is_ssd && report.health_percent.is_none() {
                match id {
                    231 | 233 | 177 if (0..=100).contains(&value) => {
                        report.health_percent = Some(value as u8);
                    }
                    202 if (0..=100).contains(&pretty) => {
                        report.health_percent = Some(100u8.saturating_sub(pretty as u8));
                    }
                    _ => {}
                }
            }
            if (id == 170 || id == 232) && report.available_spare_percent.is_none() {
                if (0..=100).contains(&value) {
                    report.available_spare_percent = Some(value as u8);
                }
                if (0..=100).contains(&threshold) && threshold > 0 {
                    report.spare_threshold_percent = Some(threshold as u8);
                }
            }

            let name = pretty_ata_attr_name(id, &raw_name, is_ssd);
            let is_failing = threshold > 0 && value <= threshold;
            let is_caution_counter = matches!(id, 5 | 196 | 197 | 198) && pretty > 0;
            let status = if is_failing {
                SmartAttrStatus::Failing
            } else if is_caution_counter {
                if caution_attr_name.is_none() {
                    caution_attr_name = Some(format!("{name}: {}", format_count_pt(pretty as u64)));
                }
                SmartAttrStatus::Warning
            } else {
                SmartAttrStatus::Ok
            };

            parsed_attrs.push(SmartAttribute {
                id_hex: format!("{id:02X}"),
                name,
                current: Some(value),
                worst: Some(worst),
                threshold: Some(threshold),
                raw_display: format_ata_pretty(id, value, pretty, pretty_unit, is_ssd),
                status,
            });
        }

        report.attributes = parsed_attrs;

        let crit_temp = report.temperature_c.is_some_and(|t| t >= 70);
        let warn_temp = report.temperature_c.is_some_and(|t| t >= 55);

        if smart_failing || attrs_failing > 0 || crit_temp {
            report.status = DriveHealthStatus::Bad;
            report.status_reason = if smart_failing {
                "SMART indica falha iminente do disco — faça backup imediatamente.".to_string()
            } else if attrs_failing > 0 {
                format!("{attrs_failing} atributo(s) SMART abaixo do limiar crítico.")
            } else {
                "Temperatura em nível crítico.".to_string()
            };
        } else if bad_sectors.is_some_and(|b| b > 0)
            || caution_attr_name.is_some()
            || report.health_percent.is_some_and(|p| p <= 10)
            || warn_temp
        {
            report.status = DriveHealthStatus::Caution;
            if let Some(b) = bad_sectors.filter(|&b| b > 0) {
                report.status_reason = format!(
                    "{} setor(es) defeituoso(s) detectado(s).",
                    format_count_pt(b)
                );
            } else if let Some(detail) = caution_attr_name {
                report.status_reason = format!("Atenção em atributo SMART ({detail}).");
            } else if warn_temp {
                report.status_reason = "Temperatura acima do recomendado (≥ 55 °C).".to_string();
            } else {
                report.status_reason = "Desgaste elevado do SSD (vida útil ≤ 10%).".to_string();
            }
        } else {
            report.status = DriveHealthStatus::Good;
            report.status_reason = match report.health_percent {
                Some(pct) => format!("SMART aprovado · {pct}% de vida útil restante"),
                None => "Todos os atributos SMART estão dentro dos limites normais.".to_string(),
            };
        }
    }
}

/// Parses JSON from Windows PowerShell (`Get-PhysicalDisk` + `Get-StorageReliabilityCounter`).
pub fn parse_windows_health_json(json: &str) -> Option<DriveHealthReport> {
    let val: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    let obj = val.as_object()?;

    let mut report = DriveHealthReport::unavailable("SMART indisponível.");
    report.source = "Windows Storage".to_string();
    report.model = obj
        .get("FriendlyName")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    report.serial = obj
        .get("SerialNumber")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    report.firmware = obj
        .get("FirmwareVersion")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    report.protocol = obj
        .get("BusType")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    report.disk_kind = obj
        .get("MediaType")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "Unspecified");

    let temp = obj
        .get("Temperature")
        .and_then(|v| v.as_i64())
        .filter(|&t| t > 0 && t < 200)
        .map(|t| t as i32);
    let wear = obj
        .get("Wear")
        .and_then(|v| v.as_u64())
        .filter(|&w| w <= 100)
        .map(|w| w as u8);
    let hours = obj.get("PowerOnHours").and_then(|v| v.as_u64());
    let read_errors = obj.get("ReadErrorsTotal").and_then(|v| v.as_u64());
    let write_errors = obj.get("WriteErrorsTotal").and_then(|v| v.as_u64());

    report.temperature_c = temp;
    report.warning_temp_c = Some(55);
    report.critical_temp_c = Some(70);
    report.health_percent = wear.map(|w| 100u8.saturating_sub(w));
    report.power_on_hours = hours;
    let total_errors = read_errors
        .unwrap_or(0)
        .saturating_add(write_errors.unwrap_or(0));
    if read_errors.is_some() || write_errors.is_some() {
        report.media_errors = Some(total_errors);
    }

    let health_str = obj
        .get("HealthStatus")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    match health_str.to_ascii_lowercase().as_str() {
        "healthy" => {
            report.status = DriveHealthStatus::Good;
            report.status_reason = match report.health_percent {
                Some(pct) => format!("Saudável · {pct}% de vida útil restante"),
                None => "Dispositivo reportado como saudável pelo Windows.".to_string(),
            };
        }
        "warning" => {
            report.status = DriveHealthStatus::Caution;
            report.status_reason =
                "O Windows reporta um aviso de integridade para este disco.".to_string();
        }
        "unhealthy" => {
            report.status = DriveHealthStatus::Bad;
            report.status_reason = "O Windows reporta falha neste disco — faça backup.".to_string();
        }
        _ => {
            report.status = DriveHealthStatus::Unavailable;
            report.status_reason = "Status SMART não informado pelo controlador.".to_string();
        }
    }

    if let Some(t) = temp {
        report.attributes.push(SmartAttribute {
            id_hex: "SMART".into(),
            name: "Temperatura".into(),
            current: None,
            worst: None,
            threshold: Some(55),
            raw_display: format_temp_c(t),
            status: if t >= 70 {
                SmartAttrStatus::Failing
            } else if t >= 55 {
                SmartAttrStatus::Warning
            } else {
                SmartAttrStatus::Ok
            },
        });
    }
    if let Some(w) = wear {
        report.attributes.push(SmartAttribute {
            id_hex: "SMART".into(),
            name: "Desgaste do dispositivo".into(),
            current: Some(i32::from(100u8.saturating_sub(w))),
            worst: None,
            threshold: None,
            raw_display: format!("{w}%"),
            status: if w >= 100 {
                SmartAttrStatus::Failing
            } else if w >= 90 {
                SmartAttrStatus::Warning
            } else {
                SmartAttrStatus::Ok
            },
        });
    }
    if let Some(h) = hours {
        report.attributes.push(SmartAttribute {
            id_hex: "SMART".into(),
            name: "Horas ligado".into(),
            current: None,
            worst: None,
            threshold: None,
            raw_display: format!("{} h", format_count_pt(h)),
            status: SmartAttrStatus::Ok,
        });
    }
    if let Some(r) = read_errors {
        report.attributes.push(SmartAttribute {
            id_hex: "SMART".into(),
            name: "Erros de leitura".into(),
            current: None,
            worst: None,
            threshold: None,
            raw_display: format_count_pt(r),
            status: if r > 0 {
                SmartAttrStatus::Warning
            } else {
                SmartAttrStatus::Ok
            },
        });
    }
    if let Some(w) = write_errors {
        report.attributes.push(SmartAttribute {
            id_hex: "SMART".into(),
            name: "Erros de escrita".into(),
            current: None,
            worst: None,
            threshold: None,
            raw_display: format_count_pt(w),
            status: if w > 0 {
                SmartAttrStatus::Warning
            } else {
                SmartAttrStatus::Ok
            },
        });
    }

    Some(report)
}

#[cfg(windows)]
mod windows_health {
    use super::*;
    use std::process::Command;

    pub fn inspect_drive_health(
        mount_point: Option<&Path>,
        device: Option<&str>,
    ) -> DriveHealthReport {
        let drive_letter = mount_point
            .and_then(|p| p.to_str())
            .or(device)
            .and_then(|s| s.chars().next())
            .filter(|c| c.is_ascii_alphabetic());

        let Some(letter) = drive_letter else {
            return DriveHealthReport::unavailable(
                "Não foi possível identificar a letra da unidade para leitura SMART.",
            );
        };

        let script = format!(
            "$p = Get-Partition -DriveLetter '{letter}' -ErrorAction Stop | Select-Object -First 1; \
             $d = Get-Disk -Number $p.DiskNumber -ErrorAction Stop; \
             $pd = Get-PhysicalDisk | Where-Object {{ $_.DeviceId -eq [string]$d.Number }} | Select-Object -First 1; \
             $r = $pd | Get-StorageReliabilityCounter -ErrorAction SilentlyContinue; \
             [PSCustomObject]@{{ \
               FriendlyName = $pd.FriendlyName; \
               SerialNumber = $pd.SerialNumber; \
               FirmwareVersion = $pd.FirmwareVersion; \
               MediaType = [string]$pd.MediaType; \
               BusType = [string]$pd.BusType; \
               HealthStatus = [string]$pd.HealthStatus; \
               Temperature = $r.Temperature; \
               Wear = $r.Wear; \
               PowerOnHours = $r.PowerOnHours; \
               ReadErrorsTotal = $r.ReadErrorsTotal; \
               WriteErrorsTotal = $r.WriteErrorsTotal \
             }} | ConvertTo-Json -Compress"
        );

        let Ok(out) = Command::new("powershell.exe")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &script,
            ])
            .output()
        else {
            return DriveHealthReport::unavailable(
                "Não foi possível consultar o subsistema de armazenamento do Windows.",
            );
        };

        if !out.status.success() {
            return DriveHealthReport::unavailable(
                "Telemetria SMART indisponível para esta unidade (pode exigir privilégios ou suporte do controlador).",
            );
        }

        let stdout = String::from_utf8_lossy(&out.stdout);
        parse_windows_health_json(&stdout).unwrap_or_else(|| {
            DriveHealthReport::unavailable("Telemetria SMART não retornada pelo Windows.")
        })
    }
}

#[cfg(target_os = "macos")]
mod macos_health {
    use super::*;
    use std::process::Command;

    pub fn inspect_drive_health(
        mount_point: Option<&Path>,
        device: Option<&str>,
    ) -> DriveHealthReport {
        let target = device
            .map(str::to_string)
            .or_else(|| mount_point.map(|p| p.display().to_string()));
        let Some(target) = target else {
            return DriveHealthReport::unavailable("Unidade não identificada.");
        };

        let Ok(out) = Command::new("/usr/sbin/diskutil")
            .args(["info", &target])
            .output()
        else {
            return DriveHealthReport::unavailable("Não foi possível executar diskutil.");
        };
        if !out.status.success() {
            return DriveHealthReport::unavailable("Informações SMART indisponíveis via diskutil.");
        }

        let text = String::from_utf8_lossy(&out.stdout);
        let mut report =
            DriveHealthReport::unavailable("SMART não suportado ou indisponível neste disco.");
        report.source = "macOS diskutil".to_string();

        for line in text.lines() {
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            if v.is_empty() {
                continue;
            }
            match k {
                "Device / Media Name" => report.model = Some(v.to_string()),
                "Protocol" => report.protocol = Some(v.to_string()),
                "Solid State" if v.eq_ignore_ascii_case("yes") => {
                    report.disk_kind = Some("SSD".to_string());
                }
                "SMART Status" => match v.to_ascii_lowercase().as_str() {
                    "verified" => {
                        report.status = DriveHealthStatus::Good;
                        report.status_reason = "SMART verificado pelo macOS.".to_string();
                    }
                    "failing" => {
                        report.status = DriveHealthStatus::Bad;
                        report.status_reason =
                            "SMART indica falha — faça backup imediatamente.".to_string();
                    }
                    _ => {
                        report.status = DriveHealthStatus::Unavailable;
                        report.status_reason = format!("SMART: {v}");
                    }
                },
                _ => {}
            }
        }

        report
    }
}

// ============================================================================
// CrystalDiskMark 8-style Benchmark Engine
// ============================================================================

/// Page-aligned buffer required for `O_DIRECT` (Linux) and `FILE_FLAG_NO_BUFFERING` (Windows).
struct AlignedBuf {
    ptr: *mut u8,
    len: usize,
    layout: Layout,
}

// SAFETY: `AlignedBuf` uniquely owns its heap allocation and never aliases it across threads.
unsafe impl Send for AlignedBuf {}
unsafe impl Sync for AlignedBuf {}

impl AlignedBuf {
    fn new(len: usize) -> io::Result<Self> {
        let aligned_len = len.max(BLOCK_ALIGN).div_ceil(BLOCK_ALIGN) * BLOCK_ALIGN;
        let layout = Layout::from_size_align(aligned_len, BLOCK_ALIGN)
            .map_err(|e| io::Error::other(e.to_string()))?;
        // SAFETY: `layout.size() > 0` and alignment is a power of two (`4096`).
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "failed to allocate aligned benchmark buffer",
            ));
        }
        Ok(Self {
            ptr,
            len: aligned_len,
            layout,
        })
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` is valid for `len` bytes for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` is uniquely owned and valid for `len` bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    /// Fills the buffer with fast pseudo-random incompressible data so transparent compression
    /// (such as Btrfs `compress=zstd` or NTFS compression) does not skew measurements.
    fn fill_incompressible(&mut self, seed: u64) {
        let mut state = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        for chunk in self.as_mut_slice().as_chunks_mut::<8>().0 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            chunk.copy_from_slice(&state.to_le_bytes());
        }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: `ptr` was allocated with `self.layout` in `AlignedBuf::new`.
        unsafe { dealloc(self.ptr, self.layout) };
    }
}

/// RAII guard that guarantees the temporary benchmark file is deleted on exit, cancel, or panic.
struct TempBenchFile(BenchPath);

/// Where the benchmark file is and, on Unix, which file it is.
#[derive(Clone)]
struct BenchPath {
    path: PathBuf,
    #[cfg(unix)]
    id: (u64, u64),
}

#[cfg(unix)]
fn file_id(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    file.metadata().map(|meta| (meta.dev(), meta.ino()))
}

impl TempBenchFile {
    /// `dir` may be writable by other users: an existing file or symlink is never reused, and
    /// the random name keeps them from blocking the benchmark by creating it first.
    fn create(dir: &Path) -> io::Result<Self> {
        let random = RandomState::new().build_hasher().finish();
        let path = dir.join(format!(".kwati-bench-{random:016x}.tmp"));
        let _file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self(BenchPath {
            #[cfg(unix)]
            id: file_id(&_file)?,
            path,
        }))
    }

    fn path(&self) -> &BenchPath {
        &self.0
    }
}

impl Drop for TempBenchFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0.path);
    }
}

fn dir_is_writable(dir: &Path) -> bool {
    let seq = BENCH_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(".kwati-probe-{}-{seq}.tmp", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn same_backing_volume(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) {
            if ma.dev() == mb.dev() {
                return true;
            }
        }
    }
    match (inspect_mount_properties(a), inspect_mount_properties(b)) {
        (Some(ma), Some(mb)) => !ma.mounted_from.is_empty() && ma.mounted_from == mb.mounted_from,
        _ => false,
    }
}

/// Finds a writable directory on the same physical volume/filesystem as `mount_point`.
///
/// If the mount root itself is owned by `root` (e.g. `/`), falls back to the user's cache or home
/// directory only when it resides on the exact same backing volume (for example Btrfs subvolumes
/// `/@` and `/@home`), never benchmarking an unrelated filesystem such as `tmpfs`.
pub fn resolve_benchmark_dir(mount_point: &Path) -> io::Result<PathBuf> {
    if dir_is_writable(mount_point) {
        return Ok(mount_point.to_path_buf());
    }

    let mut fallbacks = Vec::new();
    if let Some(cache) = dirs::cache_dir() {
        let kwati_cache = cache.join("kwati");
        if kwati_cache.exists() || fs::create_dir_all(&kwati_cache).is_ok() {
            fallbacks.push(kwati_cache);
        }
        fallbacks.push(cache);
    }
    if let Some(home) = dirs::home_dir() {
        fallbacks.push(home);
    }

    for candidate in fallbacks {
        if same_backing_volume(mount_point, &candidate) && dir_is_writable(&candidate) {
            return Ok(candidate);
        }
    }

    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "Sem permissão de escrita em {} para criar arquivo temporário de teste.",
            mount_point.display()
        ),
    ))
}

/// Opens the file made by [`TempBenchFile::create`], refusing anything put in its place since:
/// a symlink, or on Unix also a hard link to another file.
fn open_bench_file(bench: &BenchPath, write: bool, try_direct: bool) -> io::Result<(File, bool)> {
    let opened = open_nofollow(&bench.path, write, try_direct)?;
    #[cfg(unix)]
    if file_id(&opened.0)? != bench.id {
        return Err(io::Error::other(
            "O arquivo temporário foi substituído durante o teste.",
        ));
    }
    Ok(opened)
}

fn open_nofollow(path: &Path, write: bool, try_direct: bool) -> io::Result<(File, bool)> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if try_direct {
            let mut opts = OpenOptions::new();
            opts.read(true)
                .write(write)
                .custom_flags(libc::O_DIRECT | libc::O_NOFOLLOW);
            if let Ok(file) = opts.open(path) {
                return Ok((file, true));
            }
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(write).custom_flags(libc::O_NOFOLLOW);
        let file = opts.open(path)?;
        Ok((file, false))
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
        const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
        // Opens a symlink itself instead of its target.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        if try_direct {
            let mut opts = OpenOptions::new();
            opts.read(true).write(write).custom_flags(
                FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH | FILE_FLAG_OPEN_REPARSE_POINT,
            );
            if let Ok(file) = opts.open(path) {
                return Ok((file, true));
            }
        }
        let mut opts = OpenOptions::new();
        opts.read(true)
            .write(write)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let file = opts.open(path)?;
        Ok((file, false))
    }

    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let mut opts = OpenOptions::new();
        opts.read(true).write(write).custom_flags(libc::O_NOFOLLOW);
        let file = opts.open(path)?;
        if try_direct {
            // SAFETY: `F_NOCACHE` is a standard macOS fcntl taking an integer flag.
            let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) };
            return Ok((file, rc == 0));
        }
        Ok((file, false))
    }

    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = try_direct;
        let mut opts = OpenOptions::new();
        opts.read(true).write(write);
        let file = opts.open(path)?;
        Ok((file, false))
    }
}

fn drop_page_cache(file: &File) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: advising the kernel to drop cached pages for a valid open descriptor.
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = file;
    }
}

/// Prepares the temporary file with incompressible data so random/read passes hit real allocated
/// extents (avoiding sparse-file zero reads).
fn prepare_test_file(path: &BenchPath, total_bytes: u64, cancel: &AtomicBool) -> io::Result<bool> {
    let (mut file, direct_io) = open_bench_file(path, true, true)?;
    let mut buf = AlignedBuf::new(SEQ_BLOCK_BYTES)?;
    buf.fill_incompressible(0xA5A5_5A5A_1234_5678);

    let mut written = 0u64;
    while written < total_bytes {
        if cancel.load(Ordering::Relaxed) {
            return Ok(direct_io);
        }
        let to_write = ((total_bytes - written) as usize).min(SEQ_BLOCK_BYTES);
        file.write_all(&buf.as_slice()[..to_write])?;
        written += to_write as u64;
    }
    file.sync_data()?;
    if !direct_io {
        drop_page_cache(&file);
    }
    Ok(direct_io)
}

fn run_seq_pass(
    path: &BenchPath,
    total_bytes: u64,
    threads: usize,
    is_write: bool,
    direct_io: bool,
    cancel: &Arc<AtomicBool>,
) -> io::Result<Option<(f64, f64)>> {
    let threads = threads.max(1);
    let total_blocks = (total_bytes / SEQ_BLOCK_BYTES as u64).max(1);
    let blocks_per_thread = (total_blocks / threads as u64).max(1);
    let start = Instant::now();

    let mut handles = Vec::with_capacity(threads);
    for tid in 0..threads {
        let path = path.clone();
        let cancel = Arc::clone(cancel);
        let start_block = (tid as u64) * blocks_per_thread;
        let end_block = if tid + 1 == threads {
            total_blocks
        } else {
            ((tid as u64) + 1) * blocks_per_thread
        };

        handles.push(std::thread::spawn(move || -> io::Result<u64> {
            let (mut file, used_direct) = open_bench_file(&path, is_write, direct_io)?;
            if !is_write && !used_direct {
                drop_page_cache(&file);
            }
            let mut buf = AlignedBuf::new(SEQ_BLOCK_BYTES)?;
            if is_write {
                buf.fill_incompressible(0xDEAD_BEEF_u64.wrapping_add(tid as u64 * 97));
            }

            file.seek(SeekFrom::Start(start_block * SEQ_BLOCK_BYTES as u64))?;
            let pass_start = Instant::now();
            let mut bytes_done = 0u64;
            for _ in start_block..end_block {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(bytes_done);
                }
                if bytes_done > 0 && pass_start.elapsed() >= SEQ_PASS_TIME_CAP {
                    break;
                }
                if is_write {
                    file.write_all(buf.as_slice())?;
                } else {
                    file.read_exact(buf.as_mut_slice())?;
                }
                bytes_done += SEQ_BLOCK_BYTES as u64;
            }
            if is_write {
                file.sync_data()?;
                if !used_direct {
                    drop_page_cache(&file);
                }
            }
            Ok(bytes_done)
        }));
    }

    let mut total_done = 0u64;
    for handle in handles {
        let bytes = handle
            .join()
            .map_err(|_| io::Error::other("benchmark worker panicked"))??;
        total_done += bytes;
    }

    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }

    let secs = start.elapsed().as_secs_f64().max(1e-6);
    let mb_s = (total_done as f64 / (1024.0 * 1024.0)) / secs;
    let iops = (total_done as f64 / SEQ_BLOCK_BYTES as f64) / secs;
    Ok(Some((mb_s, iops)))
}

fn run_rnd4k_pass(
    path: &BenchPath,
    total_bytes: u64,
    threads: usize,
    is_write: bool,
    direct_io: bool,
    cancel: &Arc<AtomicBool>,
) -> io::Result<Option<(f64, f64)>> {
    let threads = threads.max(1);
    let total_4k_blocks = (total_bytes / RND_BLOCK_BYTES as u64).max(1);
    let start = Instant::now();

    let mut handles = Vec::with_capacity(threads);
    for tid in 0..threads {
        let path = path.clone();
        let cancel = Arc::clone(cancel);
        handles.push(std::thread::spawn(move || -> io::Result<u64> {
            let (mut file, used_direct) = open_bench_file(&path, is_write, direct_io)?;
            if !is_write && !used_direct {
                drop_page_cache(&file);
            }
            let mut buf = AlignedBuf::new(RND_BLOCK_BYTES)?;
            if is_write {
                buf.fill_incompressible(0xCAFE_BABE_u64.wrapping_add(tid as u64 * 131));
            }

            let mut rng =
                0x517C_C1B7_2722_0A95_u64 ^ (tid as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let pass_start = Instant::now();
            let mut ops = 0u64;

            loop {
                if ops.is_multiple_of(64) {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(ops);
                    }
                    if ops > 0 && pass_start.elapsed() >= RND_PASS_DURATION {
                        break;
                    }
                }
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let block_idx = rng % total_4k_blocks;
                file.seek(SeekFrom::Start(block_idx * RND_BLOCK_BYTES as u64))?;
                if is_write {
                    file.write_all(buf.as_slice())?;
                } else {
                    file.read_exact(buf.as_mut_slice())?;
                }
                ops += 1;
            }
            if is_write {
                file.sync_data()?;
                if !used_direct {
                    drop_page_cache(&file);
                }
            }
            Ok(ops)
        }));
    }

    let mut total_ops = 0u64;
    for handle in handles {
        let ops = handle
            .join()
            .map_err(|_| io::Error::other("benchmark worker panicked"))??;
        total_ops += ops;
    }

    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }

    let secs = start.elapsed().as_secs_f64().max(1e-6);
    let total_bytes_done = total_ops as f64 * RND_BLOCK_BYTES as f64;
    let mb_s = (total_bytes_done / (1024.0 * 1024.0)) / secs;
    let iops = total_ops as f64 / secs;
    Ok(Some((mb_s, iops)))
}

/// Runs a cancellable CrystalDiskMark 8-style storage benchmark on the volume hosting `mount_point`.
///
/// Returns `Ok(None)` if cancelled via `cancel`. Always cleans up its temporary file before
/// returning.
pub fn run_drive_benchmark<F>(
    mount_point: &Path,
    size: BenchmarkSize,
    cancel: &Arc<AtomicBool>,
    mut on_progress: F,
) -> io::Result<Option<BenchmarkReport>>
where
    F: FnMut(BenchmarkProgress),
{
    let target_dir = resolve_benchmark_dir(mount_point)?;
    let total_bytes = size.bytes();

    if let Some(mount) = inspect_mount_properties(&target_dir) {
        if mount.is_read_only {
            return Err(io::Error::new(
                io::ErrorKind::ReadOnlyFilesystem,
                "A unidade está montada em modo somente leitura.",
            ));
        }
        let required = total_bytes.saturating_add(MIN_FREE_HEADROOM_BYTES);
        if mount.available_bytes > 0 && mount.available_bytes < required {
            return Err(io::Error::other(format!(
                "Espaço livre insuficiente: é necessário ao menos {} livres.",
                format_size(Some(required))
            )));
        }
    }

    let bench_file = TempBenchFile::create(&target_dir)?;
    let mut rows: Vec<BenchmarkRowResult> = BenchmarkRowKind::ALL
        .into_iter()
        .map(BenchmarkRowResult::empty)
        .collect();
    let total_steps = 8usize;

    on_progress(BenchmarkProgress {
        completed_steps: 0,
        total_steps,
        current_label: format!("Preparando arquivo de teste ({})…", size.label()),
        rows: rows.clone(),
        direct_io: false,
    });

    let bench_start = Instant::now();
    let direct_io = prepare_test_file(bench_file.path(), total_bytes, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }

    let steps: [(usize, BenchmarkRowKind, bool, usize, &str); 8] = [
        (
            0,
            BenchmarkRowKind::Seq1MQ4T4,
            false,
            BENCH_THREADS,
            "SEQ1M Q4T4 · Leitura",
        ),
        (
            0,
            BenchmarkRowKind::Seq1MQ4T4,
            true,
            BENCH_THREADS,
            "SEQ1M Q4T4 · Escrita",
        ),
        (
            1,
            BenchmarkRowKind::Seq1MQ1T1,
            false,
            1,
            "SEQ1M Q1T1 · Leitura",
        ),
        (
            1,
            BenchmarkRowKind::Seq1MQ1T1,
            true,
            1,
            "SEQ1M Q1T1 · Escrita",
        ),
        (
            2,
            BenchmarkRowKind::Rnd4KQ4T4,
            false,
            BENCH_THREADS,
            "RND4K Q4T4 · Leitura",
        ),
        (
            2,
            BenchmarkRowKind::Rnd4KQ4T4,
            true,
            BENCH_THREADS,
            "RND4K Q4T4 · Escrita",
        ),
        (
            3,
            BenchmarkRowKind::Rnd4KQ1T1,
            false,
            1,
            "RND4K Q1T1 · Leitura",
        ),
        (
            3,
            BenchmarkRowKind::Rnd4KQ1T1,
            true,
            1,
            "RND4K Q1T1 · Escrita",
        ),
    ];

    for (step_idx, (row_ix, kind, is_write, threads, label)) in steps.into_iter().enumerate() {
        on_progress(BenchmarkProgress {
            completed_steps: step_idx,
            total_steps,
            current_label: format!("Executando {label}…"),
            rows: rows.clone(),
            direct_io,
        });

        let result = if kind.is_random_4k() {
            run_rnd4k_pass(
                bench_file.path(),
                total_bytes,
                threads,
                is_write,
                direct_io,
                cancel,
            )?
        } else {
            run_seq_pass(
                bench_file.path(),
                total_bytes,
                threads,
                is_write,
                direct_io,
                cancel,
            )?
        };

        let Some((mb_s, iops)) = result else {
            return Ok(None);
        };

        if is_write {
            rows[row_ix].write_mb_s = Some(mb_s);
            rows[row_ix].write_iops = Some(iops);
        } else {
            rows[row_ix].read_mb_s = Some(mb_s);
            rows[row_ix].read_iops = Some(iops);
        }

        on_progress(BenchmarkProgress {
            completed_steps: step_idx + 1,
            total_steps,
            current_label: format!("Concluído {label}"),
            rows: rows.clone(),
            direct_io,
        });
    }

    Ok(Some(BenchmarkReport {
        size,
        rows,
        direct_io,
        elapsed: bench_start.elapsed(),
        target_dir,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_throughput_iops_and_temperature() {
        assert_eq!(format_mb_s(0.0), "0,0 MB/s");
        assert_eq!(format_mb_s(542.36), "542,4 MB/s");
        assert_eq!(format_mb_s(3412.5), "3.412,5 MB/s");
        assert_eq!(format_iops(42_310.4), "42.310 IOPS");
        assert_eq!(format_temp_c(44), "44 °C");
    }

    #[test]
    fn formats_ata_ssd_life_left_and_kelvin_temperature() {
        assert_eq!(
            pretty_ata_attr_name(231, "temperature-celsius", true),
            "SSD Life Left"
        );
        assert_eq!(format_ata_pretty(231, 93, 366_150, 4, true), "93%");
        assert_eq!(format_ata_pretty(194, 29, 302_150, 4, true), "29 °C");
        assert_eq!(
            format_ata_pretty(9, 100, 90_792_000_000, 2, true),
            "25.220 h"
        );
    }

    #[test]
    fn parses_windows_storage_reliability_json() {
        let sample = r#"{
            "FriendlyName": "KINGSTON SKC3000S1024G",
            "SerialNumber": "50026B7686105802",
            "FirmwareVersion": "EIFK31.6",
            "MediaType": "SSD",
            "BusType": "NVMe",
            "HealthStatus": "Healthy",
            "Temperature": 42,
            "Wear": 14,
            "PowerOnHours": 1200,
            "ReadErrorsTotal": 0,
            "WriteErrorsTotal": 0
        }"#;
        let report = parse_windows_health_json(sample).expect("valid windows json");
        assert_eq!(report.status, DriveHealthStatus::Good);
        assert_eq!(report.health_percent, Some(86));
        assert_eq!(report.temperature_c, Some(42));
        assert_eq!(report.power_on_hours, Some(1200));
        assert_eq!(report.model.as_deref(), Some("KINGSTON SKC3000S1024G"));
        assert_eq!(report.firmware.as_deref(), Some("EIFK31.6"));
        assert!(!report.attributes.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn benchmark_file_refuses_a_link_put_in_its_place() {
        let dir = std::env::temp_dir().join(format!("kwati_bench_link_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        fs::write(&victim, "keep").unwrap();

        let bench = TempBenchFile::create(&dir).unwrap();
        assert!(open_bench_file(bench.path(), true, true).is_ok());
        let path = &bench.path().path;
        for symbolic in [true, false] {
            fs::remove_file(path).unwrap();
            if symbolic {
                std::os::unix::fs::symlink(&victim, path).unwrap();
            } else {
                fs::hard_link(&victim, path).unwrap();
            }
            for try_direct in [true, false] {
                assert!(open_bench_file(bench.path(), true, try_direct).is_err());
            }
        }
        drop(bench);

        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn aligned_buf_produces_non_zero_incompressible_data() {
        let mut buf = AlignedBuf::new(8192).unwrap();
        assert_eq!(buf.ptr as usize % BLOCK_ALIGN, 0);
        buf.fill_incompressible(12345);
        assert!(buf.as_slice().iter().any(|&b| b != 0));
        assert!(buf.as_slice().windows(8).any(|w| w != &buf.as_slice()[..8]));
    }

    #[test]
    fn benchmark_cancellation_cleans_up_temp_file() {
        let dir = std::env::temp_dir().join(format!("kwati_bench_cancel_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let cancel = Arc::new(AtomicBool::new(true));
        let res = run_drive_benchmark(&dir, BenchmarkSize::MiB64, &cancel, |_| {}).unwrap();
        assert!(res.is_none());

        let leftovers: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        let _ = fs::remove_dir_all(&dir);
        assert!(
            leftovers.is_empty(),
            "temp benchmark file must be cleaned up"
        );
    }

    #[test]
    fn benchmark_runs_and_measures_all_four_profiles() {
        let dir = std::env::temp_dir().join(format!("kwati_bench_smoke_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let mut progress_steps = Vec::new();
        let report = run_drive_benchmark(&dir, BenchmarkSize::MiB64, &cancel, |p| {
            progress_steps.push(p.completed_steps);
        })
        .unwrap()
        .expect("benchmark should complete");

        let leftovers: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        let _ = fs::remove_dir_all(&dir);

        assert!(leftovers.is_empty(), "temp benchmark file must be removed");
        assert_eq!(report.rows.len(), 4);
        for row in &report.rows {
            assert!(row.read_mb_s.is_some_and(|v| v > 0.0));
            assert!(row.write_mb_s.is_some_and(|v| v > 0.0));
            assert!(row.read_iops.is_some_and(|v| v > 0.0));
            assert!(row.write_iops.is_some_and(|v| v > 0.0));
        }
        assert!(progress_steps.contains(&8));
    }
}
