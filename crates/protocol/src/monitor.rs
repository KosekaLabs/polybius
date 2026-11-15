//! The server's resources, as its monitor reads them from the system (`GET /api/monitor`, and live, one sample after
//! another, on `GET /api/monitor/live`): for the admin, and the parties the admin lets watch the server. Sizes are in
//! bytes, rates in bytes per second, shares in percent (0 to 100), temperatures in degrees Celsius, power in watts.

use serde::{Deserialize, Serialize};

use crate::Timestamp;

/// How far back the history the monitor keeps reaches, in milliseconds.
pub const HISTORY_MS: i64 = 10 * 60_000;

/// What `PUT /api/monitor/grants/{id}` takes: whether that party may watch the server (the admin only decides; the
/// admin always may).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorGrant {
    pub may_monitor: bool,
}

/// What the monitor says. On its live connection: first `Start`, then a `Sample` each time one is taken (every two
/// seconds while someone watches).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MonitorFrame {
    /// The machine, what the monitor kept of the last minutes (oldest first), and its latest sample (none in its first
    /// seconds).
    Start {
        machine: Machine,
        history: Vec<Point>,
        latest: Option<Box<Sample>>,
    },
    Sample {
        sample: Box<Sample>,
    },
    /// The system does not give what the monitor reads (it reads Linux's `/proc` and `/sys`).
    Unavailable {
        reason: String,
    },
}

/// The machine itself: what does not change while it runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    /// Its name on the network.
    pub host: String,
    /// The operating system, as it names itself (`Ubuntu 26.04 LTS`).
    pub system: String,
    /// The kernel's release.
    pub kernel: String,
    /// The processor's model.
    pub processor: String,
    /// How many cores (logical processors) it has.
    pub cores: u32,
}

/// What the server's resources were doing at a moment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub at: Timestamp,
    /// Seconds since the system started.
    pub uptime: u64,
    pub cpu: Cpu,
    pub memory: Memory,
    /// The filesystems mounted on disks (not the system's own, in memory), each once.
    pub filesystems: Vec<Filesystem>,
    /// What each disk reads and writes.
    pub disks: Vec<DiskIo>,
    /// What each network interface receives and sends (not the loopback).
    pub interfaces: Vec<Interface>,
    /// The graphics cards, when the system has NVIDIA's `nvidia-smi` and a card.
    pub gpus: Vec<Gpu>,
    /// The temperatures the system reports, one per sensor chip.
    pub sensors: Vec<Sensor>,
    /// The processes using the processors most, then those using the most memory.
    pub by_cpu: Vec<Process>,
    pub by_memory: Vec<Process>,
    pub polybius: Own,
}

/// The processors: their use over the last interval (all of them, and each core), and the load averages.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cpu {
    pub total: f32,
    pub cores: Vec<f32>,
    /// Over 1, 5 and 15 minutes.
    pub load: [f32; 3],
}

/// The memory, as `free` counts it: used (by programs), cached (buffers and caches the system gives back when asked),
/// free, and available (free plus what can be given back), and the swap.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    pub total: u64,
    pub used: u64,
    pub cached: u64,
    pub free: u64,
    pub available: u64,
    pub swap_total: u64,
    pub swap_used: u64,
}

/// A mounted filesystem and how full it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filesystem {
    pub mount: String,
    pub device: String,
    /// Its type (`ext4`, `btrfs`…).
    pub kind: String,
    pub total: u64,
    pub used: u64,
    /// What a program may still write (without the room kept for the system).
    pub available: u64,
}

/// A disk's throughput over the last interval.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskIo {
    pub name: String,
    pub read: u64,
    pub written: u64,
}

/// A network interface's throughput over the last interval.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interface {
    pub name: String,
    pub received: u64,
    pub sent: u64,
}

/// A graphics card: what it reports (each figure, if it reports it), and the processes using it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gpu {
    pub index: u32,
    pub name: String,
    pub utilisation: Option<f32>,
    pub memory_used: Option<u64>,
    pub memory_total: Option<u64>,
    pub temperature: Option<f32>,
    pub power: Option<f32>,
    pub power_limit: Option<f32>,
    pub processes: Vec<GpuProcess>,
}

/// A process using a graphics card, and the card's memory it holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuProcess {
    pub pid: u32,
    pub name: String,
    pub user: String,
    pub memory: Option<u64>,
}

/// A temperature the system reports: its sensor (the chip, and the reading's own name if it has one).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sensor {
    pub name: String,
    pub celsius: f32,
}

/// A process: its name (never its arguments, which may hold secrets), its user, its share of one core over the last
/// interval (as `top` counts it: 200 for two cores' worth) and its memory (resident).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    pub user: String,
    pub cpu: f32,
    pub memory: u64,
}

/// Polybius itself: its own process, and with everything it runs (the agent's sessions, their builds and commands);
/// its database and its data folder (measured every few minutes while someone watches: none until then); the agent's
/// work, when it has one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Own {
    pub cpu: f32,
    pub memory: u64,
    pub tree_cpu: f32,
    pub tree_memory: u64,
    /// How many processes it runs besides itself.
    pub children: u32,
    pub database: u64,
    pub data: Option<u64>,
    pub agent: Option<AgentLoad>,
}

/// The agent's work: pieces under way (and how many of them wait their turn), resident sessions (and how many are in a
/// turn), subagents at work, and whether a build holds the build slot (none when it could not be told).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentLoad {
    pub work: u32,
    pub waiting: u32,
    pub sessions: u32,
    pub sessions_at_work: u32,
    pub subagents: u32,
    pub building: Option<bool>,
}

/// What the history keeps of a sample: the figures the charts draw.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub at: Timestamp,
    pub cpu: f32,
    pub memory: u64,
    pub swap: u64,
    /// All disks together.
    pub read: u64,
    pub written: u64,
    /// All interfaces together.
    pub received: u64,
    pub sent: u64,
    /// Each card's use and memory used, in the order of `Sample::gpus`.
    pub gpus: Vec<GpuPoint>,
    /// Polybius with everything it runs.
    pub polybius: f32,
}

/// What the history keeps of a graphics card.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuPoint {
    pub utilisation: f32,
    pub memory: u64,
}

impl Point {
    /// What the history keeps of `sample`.
    pub fn of(sample: &Sample) -> Self {
        Self {
            at: sample.at,
            cpu: sample.cpu.total,
            memory: sample.memory.used,
            swap: sample.memory.swap_used,
            read: sample.disks.iter().map(|d| d.read).sum(),
            written: sample.disks.iter().map(|d| d.written).sum(),
            received: sample.interfaces.iter().map(|i| i.received).sum(),
            sent: sample.interfaces.iter().map(|i| i.sent).sum(),
            gpus: sample
                .gpus
                .iter()
                .map(|g| GpuPoint { utilisation: g.utilisation.unwrap_or(0.0), memory: g.memory_used.unwrap_or(0) })
                .collect(),
            polybius: sample.polybius.tree_cpu,
        }
    }
}
