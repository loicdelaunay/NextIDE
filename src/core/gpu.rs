//! The graphics card, for the local AI model: an NVIDIA card (name, video memory, CUDA
//! version of its driver) found with `nvidia-smi`, which comes with the driver.

use super::process::{self, ProcessSpec};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    pub name: String,
    pub vram_mb: u64,
    /// CUDA version the driver supports (major, minor).
    pub cuda: Option<(u32, u32)>,
    pub driver: String,
}

impl Gpu {
    pub fn summary(&self) -> String {
        let memory = format!("{:.0} GB", self.vram_mb as f64 / 1024.0);
        match self.cuda {
            Some((major, minor)) => format!("{} · {memory} · CUDA {major}.{minor}", self.name),
            None => format!("{} · {memory}", self.name),
        }
    }
}

fn nvidia_smi() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        candidates.push(PathBuf::from(r"C:\Windows\System32\nvidia-smi.exe"));
        candidates.push(PathBuf::from(r"C:\Program Files\NVIDIA Corporation\NVSMI\nvidia-smi.exe"));
    }
    candidates.into_iter().find(|p| p.is_file()).or_else(|| super::toolchain::which("nvidia-smi", None))
}

/// The NVIDIA card with the most video memory, if any (runs `nvidia-smi`: call it from a
/// worker thread).
pub fn detect_nvidia() -> Option<Gpu> {
    let program = nvidia_smi()?;
    let query = ProcessSpec { program: program.clone(), args: vec!["--query-gpu=name,memory.total,driver_version".into(), "--format=csv,noheader,nounits".into()], ..ProcessSpec::default() };
    let output = process::capture(&query).ok().filter(|o| o.ok())?;
    let header = process::capture(&ProcessSpec { program, ..ProcessSpec::default() }).ok().map(|o| o.stdout).unwrap_or_default();
    let mut gpus = parse_query(&output.stdout);
    let cuda = parse_cuda_version(&header);
    for gpu in &mut gpus {
        gpu.cuda = cuda;
    }
    gpus.into_iter().max_by_key(|g| g.vram_mb)
}

/// "NVIDIA GeForce RTX 4070, 12282, 560.94" lines.
pub fn parse_query(text: &str) -> Vec<Gpu> {
    text.lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split(',').map(str::trim).collect();
            let name = parts.first().filter(|n| !n.is_empty())?.to_string();
            let vram_mb = parts.get(1)?.parse::<u64>().ok()?;
            Some(Gpu { name, vram_mb, cuda: None, driver: parts.get(2).unwrap_or(&"").to_string() })
        })
        .collect()
}

/// "| NVIDIA-SMI 560.94   Driver Version: 560.94   CUDA Version: 12.6 |" → (12, 6).
pub fn parse_cuda_version(text: &str) -> Option<(u32, u32)> {
    let rest = text.split("CUDA Version:").nth(1)?;
    let version: String = rest.trim().chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let mut parts = version.split('.');
    Some((parts.next()?.parse().ok()?, parts.next().unwrap_or("0").parse().ok()?))
}

/// Memory of the machine in MB (to recommend a model for the CPU), when it can be read.
pub fn system_memory_mb() -> Option<u64> {
    if cfg!(target_os = "linux") {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = text.lines().find(|l| l.starts_with("MemTotal:"))?.split_whitespace().nth(1)?.parse().ok()?;
        return Some(kb / 1024);
    }
    if cfg!(windows) {
        let spec = ProcessSpec { program: PathBuf::from("powershell"), args: ["-NoProfile", "-Command", "(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory"].map(String::from).to_vec(), ..ProcessSpec::default() };
        let bytes: u64 = process::capture(&spec).ok()?.stdout.trim().parse().ok()?;
        return Some(bytes / 1024 / 1024);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nvidia_smi() {
        let gpus = parse_query("NVIDIA GeForce RTX 4070, 12282, 560.94\nNVIDIA GeForce GTX 1050, 2048, 560.94\n");
        assert_eq!(gpus.len(), 2);
        assert_eq!((gpus[0].name.as_str(), gpus[0].vram_mb), ("NVIDIA GeForce RTX 4070", 12282));
        assert_eq!(parse_cuda_version("| NVIDIA-SMI 560.94     Driver Version: 560.94     CUDA Version: 12.6     |"), Some((12, 6)));
        assert_eq!(parse_cuda_version("no gpu"), None);
        assert_eq!(Gpu { name: "RTX".into(), vram_mb: 12288, cuda: Some((12, 6)), driver: String::new() }.summary(), "RTX · 12 GB · CUDA 12.6");
    }
}
