//! Host metrics (`docs/02-plan.md` §5.5), from `sysinfo`: total CPU, memory, free space on the data
//! folder's volume, network traffic, and hd2sm's own CPU and memory. Values per sample:
//!
//! | Name | Unit |
//! |---|---|
//! | `cpu` | percent of the whole machine |
//! | `memory_used_mb`, `memory_total_mb` | MiB |
//! | `disk_free_gb` | GiB on the data folder's volume |
//! | `net_rx_kbps`, `net_tx_kbps` | KiB/s over all interfaces since the last sample |
//! | `hd2sm_cpu` | percent of one core |
//! | `hd2sm_memory_mb` | MiB |
//!
//! CPU and network need two samples; the first sample leaves them out.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use sysinfo::{Disks, Networks, Pid, ProcessesToUpdate, System};

const MIB: f64 = 1024.0 * 1024.0;

pub struct HostSampler {
    system: System,
    disks: Disks,
    networks: Networks,
    own: Option<Pid>,
    data_dir: PathBuf,
    last: Option<Instant>,
}

impl HostSampler {
    pub fn new(data_dir: &Path) -> Result<Self, String> {
        let error = |e: sysinfo::Error| e.to_string();
        Ok(Self {
            system: System::new().map_err(error)?,
            disks: Disks::new_with_refreshed_list().map_err(error)?,
            networks: Networks::new_with_refreshed_list().map_err(error)?,
            own: sysinfo::get_current_pid().ok(),
            data_dir: std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf()),
            last: None,
        })
    }

    pub fn sample(&mut self) -> BTreeMap<String, f64> {
        let mut values = BTreeMap::new();
        let mut put = |name: &str, value: f64| {
            if value.is_finite() {
                values.insert(name.to_owned(), value);
            }
        };
        let now = Instant::now();
        let elapsed = self.last.map(|last| now.duration_since(last).as_secs_f64());
        self.last = Some(now);

        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        if elapsed.is_some() {
            put("cpu", f64::from(self.system.global_cpu_usage()));
        }
        put("memory_used_mb", self.system.used_memory() as f64 / MIB);
        put("memory_total_mb", self.system.total_memory() as f64 / MIB);

        self.disks.refresh(false);
        if let Some(free) = self.data_volume_free() {
            put("disk_free_gb", free as f64 / MIB / 1024.0);
        }

        self.networks.refresh(true);
        if let Some(seconds) = elapsed.filter(|s| *s > 0.0) {
            let (rx, tx) = (&self.networks)
                .into_iter()
                .fold((0u64, 0u64), |(rx, tx), (_, data)| {
                    (rx + data.received(), tx + data.transmitted())
                });
            put("net_rx_kbps", rx as f64 / 1024.0 / seconds);
            put("net_tx_kbps", tx as f64 / 1024.0 / seconds);
        }

        if let Some(pid) = self.own {
            self.system
                .refresh_processes(ProcessesToUpdate::Some(&[pid]), false);
            if let Some(process) = self.system.process(pid) {
                if elapsed.is_some() {
                    put("hd2sm_cpu", f64::from(process.cpu_usage()));
                }
                put("hd2sm_memory_mb", process.memory() as f64 / MIB);
            }
        }
        values
    }

    /// Free bytes on the volume holding the data folder (the longest matching mount point).
    fn data_volume_free(&self) -> Option<u64> {
        let data = self.data_dir.to_string_lossy().to_lowercase();
        (&self.disks)
            .into_iter()
            .filter(|disk| {
                let mount = disk.mount_point().to_string_lossy().to_lowercase();
                !mount.is_empty() && data.starts_with(&mount)
            })
            .max_by_key(|disk| disk.mount_point().as_os_str().len())
            .map(|disk| disk.available_space())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_have_memory_and_later_cpu() {
        let dir = std::env::temp_dir();
        let mut sampler = HostSampler::new(&dir).expect("sysinfo works here");
        let first = sampler.sample();
        assert!(first["memory_total_mb"] > 0.0);
        assert!(!first.contains_key("cpu"), "CPU needs two samples");
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        let second = sampler.sample();
        assert!(second.contains_key("cpu"));
        assert!(second.contains_key("net_rx_kbps"));
        assert!(second["hd2sm_memory_mb"] > 0.0);
        assert!(
            second.get("disk_free_gb").is_some_and(|free| *free > 0.0),
            "{second:?}"
        );
    }
}
