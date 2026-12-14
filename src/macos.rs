use crate::model::{MemoryPressure, Snapshot, SystemMetrics};
use crate::repo::{RawProcess, RepoResolver};
use std::collections::{BTreeSet, HashMap};
use std::ffi::{CStr, CString};
use std::mem::{size_of, zeroed};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

// macOS libproc FFI bindings (not all functions are re-exported by libc)
#[cfg(target_os = "macos")]
mod ffi {
    use libc::{c_int, c_void, rusage_info_t};

    pub const PROC_PIDTBSDINFO: c_int = 3;
    pub const PROC_PIDVNODEPATHINFO: c_int = 9;
    pub const PROC_PIDLISTFDS: c_int = 1;
    pub const PROC_PIDFDSOCKETINFO: c_int = 3;
    pub const PROX_FDTYPE_SOCKET: u32 = 2;
    pub const SOCKINFO_TCP: c_int = 2;
    pub const TSI_S_LISTEN: c_int = 1;
    pub const RUSAGE_INFO_V4: c_int = 4;

    extern "C" {
        pub fn proc_listallpids(buffer: *mut c_void, buffersize: c_int) -> c_int;
        pub fn proc_pidinfo(
            pid: c_int,
            flavor: c_int,
            arg: u64,
            buffer: *mut c_void,
            buffersize: c_int,
        ) -> c_int;
        pub fn proc_pidfdinfo(
            pid: c_int,
            fd: c_int,
            flavor: c_int,
            buffer: *mut c_void,
            buffersize: c_int,
        ) -> c_int;
        pub fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut rusage_info_t) -> c_int;
    }
}

#[derive(Debug, Clone, Copy)]
struct PrevCpuTicks {
    user: u32,
    system: u32,
    idle: u32,
    nice: u32,
}

#[derive(Debug, Clone)]
struct StaticHardware {
    chip_name: String,
    total_cores: u32,
    p_cores: u32,
    e_cores: u32,
    mem_total_bytes: u64,
    timebase_numer: u64,
    timebase_denom: u64,
    my_uid: u32,
}

#[derive(Debug, Clone)]
struct PsFallbackRow {
    ppid: i32,
    uid: u32,
    cpu_pct: f64,
    rss_bytes: u64,
    comm: String,
}

pub struct MacCollector {
    hw: StaticHardware,
    resolver: RepoResolver,
    prev_sample_at: Option<Instant>,
    prev_proc_cpu_ns: HashMap<i32, u64>,
    prev_proc_gpu_ns: HashMap<i32, u64>,
    prev_sys_cpu: Option<PrevCpuTicks>,
    include_gpu: bool,
    include_ports: bool,
}

impl MacCollector {
    pub fn new(check_dirty: bool, git_only: bool, include_gpu: bool, include_ports: bool) -> Self {
        let hw = read_static_hardware();
        Self {
            hw,
            resolver: RepoResolver::new(check_dirty, git_only),
            prev_sample_at: None,
            prev_proc_cpu_ns: HashMap::new(),
            prev_proc_gpu_ns: HashMap::new(),
            prev_sys_cpu: None,
            include_gpu,
            include_ports,
        }
    }

    /// Take a fast baseline reading so the very first displayed snapshot has non-zero CPU/GPU deltas.
    pub fn prime(&mut self) {
        let now = Instant::now();
        self.prev_sys_cpu = read_host_cpu_ticks();
        let pids = list_all_pids();
        let mut cpu_map = HashMap::with_capacity(pids.len());
        for pid in pids {
            if let Some((cpu_ns, _)) = read_proc_rusage(pid, &self.hw) {
                cpu_map.insert(pid, cpu_ns);
            }
        }
        self.prev_proc_cpu_ns = cpu_map;
        if self.include_gpu {
            self.prev_proc_gpu_ns = read_per_pid_gpu_ns();
        }
        self.prev_sample_at = Some(now);
    }

    pub fn collect(&mut self) -> Snapshot {
        let started = Instant::now();
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let dt_secs = self
            .prev_sample_at
            .map(|prev| started.duration_since(prev).as_secs_f64())
            .unwrap_or(0.0);
        let dt_ns = dt_secs * 1_000_000_000.0;

        // Spawn ioreg reads concurrently? Actually 2x 22ms sequentially is ~44ms, or parallel threads ~24ms.
        // Let's run GPU IORegistry reads on scoped threads while scanning processes via libproc!
        let include_gpu = self.include_gpu;
        let (gpu_sys, cur_gpu_ns, ps_fallback, pids) = std::thread::scope(|s| {
            let h_gpu_sys = s.spawn(move || {
                if include_gpu {
                    read_gpu_system_stats()
                } else {
                    GpuSystemStats::default()
                }
            });
            let h_gpu_pids = s.spawn(move || {
                if include_gpu {
                    read_per_pid_gpu_ns()
                } else {
                    HashMap::new()
                }
            });
            let h_ps = s.spawn(read_ps_fallback);
            let pids = list_all_pids();

            (
                h_gpu_sys.join().unwrap_or_default(),
                h_gpu_pids.join().unwrap_or_default(),
                h_ps.join().unwrap_or_default(),
                pids,
            )
        });

        // System CPU & Memory
        let cur_sys_cpu = read_host_cpu_ticks();
        let (cpu_total_pct, cpu_user_pct, cpu_sys_pct) =
            compute_sys_cpu_pct(self.prev_sys_cpu, cur_sys_cpu);
        self.prev_sys_cpu = cur_sys_cpu;

        let (mem_used, mem_app, mem_wired, mem_compressed) = read_vm_memory(&self.hw);
        let (swap_used, swap_total) = read_swap_usage();
        let load_avg = read_load_avg();
        let mem_pressure = read_mem_pressure();

        let mut next_proc_cpu_ns = HashMap::with_capacity(pids.len());
        let mut raw_procs = Vec::with_capacity(pids.len());

        for pid in pids {
            if pid <= 0 {
                continue;
            }

            let bsd = read_proc_bsdinfo(pid);
            let rusage = read_proc_rusage(pid, &self.hw);

            let (ppid, uid, mut name, start_sec) = if let Some(b) = bsd {
                let n = extract_bsd_name(&b);
                (b.pbi_ppid as i32, b.pbi_uid, n, b.pbi_start_tvsec)
            } else if let Some(ps) = ps_fallback.get(&pid) {
                (ps.ppid, ps.uid, ps.comm.clone(), 0)
            } else {
                continue;
            };

            let age_secs = if start_sec > 0 && now_unix >= start_sec {
                now_unix - start_sec
            } else {
                0
            };

            let (cpu_pct, mem_bytes) = if let Some((cpu_ns, phys_footprint)) = rusage {
                next_proc_cpu_ns.insert(pid, cpu_ns);
                let cpu = if dt_ns > 1_000_000.0 {
                    if let Some(&prev_ns) = self.prev_proc_cpu_ns.get(&pid) {
                        if cpu_ns >= prev_ns {
                            ((cpu_ns - prev_ns) as f64 / dt_ns) * 100.0
                        } else {
                            0.0
                        }
                    } else {
                        ps_fallback.get(&pid).map(|r| r.cpu_pct).unwrap_or(0.0)
                    }
                } else {
                    ps_fallback.get(&pid).map(|r| r.cpu_pct).unwrap_or(0.0)
                };
                (cpu, phys_footprint)
            } else if let Some(ps) = ps_fallback.get(&pid) {
                (ps.cpu_pct, ps.rss_bytes)
            } else {
                (0.0, 0)
            };

            let gpu_pct = if include_gpu && dt_ns > 1_000_000.0 {
                if let (Some(&cur_g), Some(&prev_g)) =
                    (cur_gpu_ns.get(&pid), self.prev_proc_gpu_ns.get(&pid))
                {
                    if cur_g >= prev_g {
                        (((cur_g - prev_g) as f64 / dt_ns) * 100.0).min(100.0)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            };

            // Only query cwd/args/ports for processes we can inspect (our own UID or non-kernel)
            let is_mine = uid == self.hw.my_uid;
            let cwd = if is_mine { read_proc_cwd(pid) } else { None };
            let (exe_path, args) = if is_mine {
                read_proc_args(pid)
            } else {
                (None, Vec::new())
            };
            if name.is_empty() {
                if let Some(ref exe) = exe_path {
                    name = std::path::Path::new(exe)
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| format!("pid {}", pid));
                } else if let Some(ps) = ps_fallback.get(&pid) {
                    name = ps.comm.clone();
                }
            }
            let ports = if is_mine && self.include_ports {
                read_proc_listening_ports(pid)
            } else {
                Vec::new()
            };

            raw_procs.push(RawProcess {
                pid,
                ppid,
                uid,
                name,
                exe_path,
                args,
                cwd,
                cpu_pct,
                mem_bytes,
                gpu_pct,
                age_secs,
                ports,
            });
        }

        self.prev_proc_cpu_ns = next_proc_cpu_ns;
        if include_gpu {
            self.prev_proc_gpu_ns = cur_gpu_ns;
        }
        self.prev_sample_at = Some(started);

        let repos = self.resolver.group_processes(raw_procs, self.hw.my_uid);

        let system = SystemMetrics {
            chip_name: self.hw.chip_name.clone(),
            total_cores: self.hw.total_cores,
            p_cores: self.hw.p_cores,
            e_cores: self.hw.e_cores,
            cpu_total_pct,
            cpu_user_pct,
            cpu_sys_pct,
            load_avg,
            mem_total_bytes: self.hw.mem_total_bytes,
            mem_used_bytes: mem_used,
            mem_app_bytes: mem_app,
            mem_wired_bytes: mem_wired,
            mem_compressed_bytes: mem_compressed,
            swap_used_bytes: swap_used,
            swap_total_bytes: swap_total,
            mem_pressure,
            gpu_util_pct: gpu_sys.device_util_pct,
            gpu_renderer_pct: gpu_sys.renderer_util_pct,
            gpu_tiler_pct: gpu_sys.tiler_util_pct,
            gpu_in_use_bytes: gpu_sys.in_use_mem_bytes,
            gpu_alloc_bytes: gpu_sys.alloc_mem_bytes,
        };

        Snapshot {
            timestamp_unix: now_unix,
            sample_duration_ms: started.elapsed().as_millis() as u64,
            system,
            repos,
        }
    }
}

/// Safely terminate user-owned processes in a repo group, skipping repotop itself and its parent.
pub fn signal_processes(pids: &[i32], force: bool) -> (usize, usize) {
    let my_pid = std::process::id() as i32;
    let my_ppid = unsafe { libc::getppid() };
    let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
    let mut sent = 0usize;
    let mut failed = 0usize;
    for &pid in pids {
        if pid <= 1 || pid == my_pid || pid == my_ppid {
            continue;
        }
        let rc = unsafe { libc::kill(pid, sig) };
        if rc == 0 {
            sent += 1;
        } else {
            failed += 1;
        }
    }
    (sent, failed)
}

#[allow(deprecated)]
fn read_static_hardware() -> StaticHardware {
    let chip_name =
        sysctl_string("machdep.cpu.brand_string").unwrap_or_else(|| "Apple Silicon".into());
    let total_cores = sysctl_u32("hw.ncpu").unwrap_or(1);
    let p_cores = sysctl_u32("hw.perflevel0.physicalcpu").unwrap_or(total_cores);
    let e_cores = sysctl_u32("hw.perflevel1.physicalcpu").unwrap_or(0);
    let mem_total_bytes = sysctl_u64("hw.memsize").unwrap_or(0);

    let mut tb: libc::mach_timebase_info_data_t = unsafe { zeroed() };
    unsafe {
        libc::mach_timebase_info(&mut tb);
    }
    let numer = if tb.numer == 0 { 1 } else { tb.numer as u64 };
    let denom = if tb.denom == 0 { 1 } else { tb.denom as u64 };
    let my_uid = unsafe { libc::getuid() };

    StaticHardware {
        chip_name,
        total_cores,
        p_cores,
        e_cores,
        mem_total_bytes,
        timebase_numer: numer,
        timebase_denom: denom,
        my_uid,
    }
}

fn sysctl_string(name: &str) -> Option<String> {
    let cname = CString::new(name).ok()?;
    let mut len: usize = 0;
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len];
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    if let Some(nul) = buf.iter().position(|&b| b == 0) {
        buf.truncate(nul);
    }
    String::from_utf8(buf).ok().map(|s| s.trim().to_string())
}

fn sysctl_u32(name: &str) -> Option<u32> {
    let cname = CString::new(name).ok()?;
    let mut val: u32 = 0;
    let mut len = size_of::<u32>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            &mut val as *mut u32 as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        Some(val)
    } else {
        None
    }
}

fn sysctl_u64(name: &str) -> Option<u64> {
    let cname = CString::new(name).ok()?;
    let mut val: u64 = 0;
    let mut len = size_of::<u64>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            &mut val as *mut u64 as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        Some(val)
    } else {
        None
    }
}

fn read_load_avg() -> [f64; 3] {
    let mut avgs = [0.0f64; 3];
    let rc = unsafe { libc::getloadavg(avgs.as_mut_ptr(), 3) };
    if rc == 3 {
        avgs
    } else {
        [0.0; 3]
    }
}

fn read_mem_pressure() -> MemoryPressure {
    match sysctl_u32("kern.memorystatus_vm_pressure_level").unwrap_or(1) {
        4 => MemoryPressure::Critical,
        2 => MemoryPressure::Warn,
        _ => MemoryPressure::Low,
    }
}

fn read_swap_usage() -> (u64, u64) {
    let mut mib = [libc::CTL_VM, libc::VM_SWAPUSAGE];
    let mut xsw: libc::xsw_usage = unsafe { zeroed() };
    let mut len = size_of::<libc::xsw_usage>();
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            &mut xsw as *mut libc::xsw_usage as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        (xsw.xsu_used, xsw.xsu_total)
    } else {
        (0, 0)
    }
}

#[allow(deprecated)]
fn read_host_cpu_ticks() -> Option<PrevCpuTicks> {
    let host = unsafe { libc::mach_host_self() };
    let mut info: libc::host_cpu_load_info_data_t = unsafe { zeroed() };
    let mut count = (size_of::<libc::host_cpu_load_info_data_t>() / size_of::<libc::integer_t>())
        as libc::mach_msg_type_number_t;
    let kr = unsafe {
        libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            &mut info as *mut _ as libc::host_info_t,
            &mut count,
        )
    };
    if kr != libc::KERN_SUCCESS {
        return None;
    }
    Some(PrevCpuTicks {
        user: info.cpu_ticks[libc::CPU_STATE_USER as usize],
        system: info.cpu_ticks[libc::CPU_STATE_SYSTEM as usize],
        idle: info.cpu_ticks[libc::CPU_STATE_IDLE as usize],
        nice: info.cpu_ticks[libc::CPU_STATE_NICE as usize],
    })
}

fn compute_sys_cpu_pct(prev: Option<PrevCpuTicks>, cur: Option<PrevCpuTicks>) -> (f64, f64, f64) {
    let (Some(p), Some(c)) = (prev, cur) else {
        return (0.0, 0.0, 0.0);
    };
    let du = c.user.wrapping_sub(p.user) as f64;
    let ds = c.system.wrapping_sub(p.system) as f64;
    let di = c.idle.wrapping_sub(p.idle) as f64;
    let dn = c.nice.wrapping_sub(p.nice) as f64;
    let total = du + ds + di + dn;
    if total <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let user_pct = ((du + dn) / total) * 100.0;
    let sys_pct = (ds / total) * 100.0;
    let total_pct = ((du + dn + ds) / total) * 100.0;
    (total_pct, user_pct, sys_pct)
}

#[allow(deprecated)]
fn read_vm_memory(hw: &StaticHardware) -> (u64, u64, u64, u64) {
    let host = unsafe { libc::mach_host_self() };
    let mut vm: libc::vm_statistics64 = unsafe { zeroed() };
    let mut count = (size_of::<libc::vm_statistics64>() / size_of::<libc::integer_t>())
        as libc::mach_msg_type_number_t;
    let kr = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            &mut vm as *mut _ as libc::host_info64_t,
            &mut count,
        )
    };
    if kr != libc::KERN_SUCCESS {
        return (0, 0, 0, 0);
    }
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    // Activity Monitor formula:
    // App Memory = (internal_page_count - purgeable_count) * page_size
    // Wired      = wire_count * page_size
    // Compressed = compressor_page_count * page_size
    // Used       = App + Wired + Compressed
    let app = (vm.internal_page_count as u64)
        .saturating_sub(vm.purgeable_count as u64)
        .saturating_mul(page_size);
    let wired = (vm.wire_count as u64).saturating_mul(page_size);
    let compressed = (vm.compressor_page_count as u64).saturating_mul(page_size);
    let used = app
        .saturating_add(wired)
        .saturating_add(compressed)
        .min(hw.mem_total_bytes);
    (used, app, wired, compressed)
}

fn list_all_pids() -> Vec<i32> {
    let est = unsafe { ffi::proc_listallpids(std::ptr::null_mut(), 0) };
    if est <= 0 {
        return Vec::new();
    }
    let cap = (est as usize) + 128;
    let mut pids = vec![0i32; cap];
    let bytes = unsafe {
        ffi::proc_listallpids(
            pids.as_mut_ptr() as *mut libc::c_void,
            (cap * size_of::<i32>()) as libc::c_int,
        )
    };
    if bytes <= 0 {
        return Vec::new();
    }
    // Note: proc_listallpids returns the count of PIDs (NOT bytes) on macOS!
    let count = (bytes as usize).min(cap);
    pids.truncate(count);
    pids.retain(|&p| p > 0);
    pids
}

fn read_proc_bsdinfo(pid: i32) -> Option<libc::proc_bsdinfo> {
    let mut info: libc::proc_bsdinfo = unsafe { zeroed() };
    let rc = unsafe {
        ffi::proc_pidinfo(
            pid,
            ffi::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut _ as *mut libc::c_void,
            size_of::<libc::proc_bsdinfo>() as libc::c_int,
        )
    };
    if rc as usize == size_of::<libc::proc_bsdinfo>() {
        Some(info)
    } else {
        None
    }
}

fn extract_bsd_name(b: &libc::proc_bsdinfo) -> String {
    let pbi_name = unsafe { CStr::from_ptr(b.pbi_name.as_ptr()) }
        .to_string_lossy()
        .trim()
        .to_string();
    if !pbi_name.is_empty() {
        return pbi_name;
    }
    unsafe { CStr::from_ptr(b.pbi_comm.as_ptr()) }
        .to_string_lossy()
        .trim()
        .to_string()
}

fn read_proc_rusage(pid: i32, hw: &StaticHardware) -> Option<(u64, u64)> {
    let mut ru: libc::rusage_info_v4 = unsafe { zeroed() };
    let rc = unsafe {
        ffi::proc_pid_rusage(
            pid,
            ffi::RUSAGE_INFO_V4,
            &mut ru as *mut libc::rusage_info_v4 as *mut libc::rusage_info_t,
        )
    };
    if rc != 0 {
        return None;
    }
    let total_ticks = ru.ri_user_time.saturating_add(ru.ri_system_time);
    let cpu_ns =
        ((total_ticks as u128 * hw.timebase_numer as u128) / hw.timebase_denom as u128) as u64;
    Some((cpu_ns, ru.ri_phys_footprint))
}

fn read_proc_cwd(pid: i32) -> Option<String> {
    let mut info: libc::proc_vnodepathinfo = unsafe { zeroed() };
    let rc = unsafe {
        ffi::proc_pidinfo(
            pid,
            ffi::PROC_PIDVNODEPATHINFO,
            0,
            &mut info as *mut _ as *mut libc::c_void,
            size_of::<libc::proc_vnodepathinfo>() as libc::c_int,
        )
    };
    if rc <= 0 {
        return None;
    }
    let s = unsafe { CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr() as *const libc::c_char) }
        .to_string_lossy()
        .to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn read_proc_args(pid: i32) -> (Option<String>, Vec<String>) {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: usize = 0;
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size < 4 {
        return (None, Vec::new());
    }
    let cap = size.min(128 * 1024);
    let mut buf = vec![0u8; cap];
    let mut actual = cap;
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut actual,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || actual < 4 {
        return (None, Vec::new());
    }
    buf.truncate(actual);

    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]).clamp(0, 256) as usize;
    let mut idx = 4;

    // 1. Exec path (nul-terminated)
    let exe_start = idx;
    while idx < buf.len() && buf[idx] != 0 {
        idx += 1;
    }
    let exe_path = if idx > exe_start {
        Some(String::from_utf8_lossy(&buf[exe_start..idx]).to_string())
    } else {
        None
    };

    // 2. Skip padding nul bytes
    while idx < buf.len() && buf[idx] == 0 {
        idx += 1;
    }

    // 3. Parse argc nul-terminated arguments
    let mut args = Vec::with_capacity(argc.min(32));
    for _ in 0..argc {
        if idx >= buf.len() {
            break;
        }
        let start = idx;
        while idx < buf.len() && buf[idx] != 0 {
            idx += 1;
        }
        args.push(String::from_utf8_lossy(&buf[start..idx]).to_string());
        if idx < buf.len() {
            idx += 1; // skip single nul terminator
        }
    }

    (exe_path, args)
}

fn read_proc_listening_ports(pid: i32) -> Vec<u16> {
    let needed =
        unsafe { ffi::proc_pidinfo(pid, ffi::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return Vec::new();
    }
    let count = (needed as usize / size_of::<libc::proc_fdinfo>()).min(4096);
    let mut fds = vec![unsafe { zeroed::<libc::proc_fdinfo>() }; count];
    let bytes = unsafe {
        ffi::proc_pidinfo(
            pid,
            ffi::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr() as *mut libc::c_void,
            (count * size_of::<libc::proc_fdinfo>()) as libc::c_int,
        )
    };
    if bytes <= 0 {
        return Vec::new();
    }
    let actual = (bytes as usize / size_of::<libc::proc_fdinfo>()).min(count);
    let mut ports = BTreeSet::new();

    // Exact macOS ABI layout of `struct socket_fdinfo` (sys/proc_info.h, 792 bytes)
    #[repr(C, align(8))]
    struct RawSocketFdInfo([u8; 792]);

    const OFF_SOI_FAMILY: usize = 184;
    const OFF_SOI_KIND: usize = 256;
    const OFF_TCP_LPORT: usize = 268;
    const OFF_TCP_STATE: usize = 344;

    let read_i32 = |buf: &[u8; 792], off: usize| -> i32 {
        i32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    };

    for fd in &fds[..actual] {
        if fd.proc_fdtype != ffi::PROX_FDTYPE_SOCKET {
            continue;
        }
        let mut sinfo = RawSocketFdInfo([0u8; 792]);
        let rc = unsafe {
            ffi::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                ffi::PROC_PIDFDSOCKETINFO,
                sinfo.0.as_mut_ptr() as *mut libc::c_void,
                sinfo.0.len() as libc::c_int,
            )
        };
        if rc as usize != sinfo.0.len() {
            continue;
        }
        let soi_kind = read_i32(&sinfo.0, OFF_SOI_KIND);
        if soi_kind != ffi::SOCKINFO_TCP {
            continue;
        }
        let soi_family = read_i32(&sinfo.0, OFF_SOI_FAMILY);
        if soi_family != libc::AF_INET && soi_family != libc::AF_INET6 {
            continue;
        }
        let tcp_state = read_i32(&sinfo.0, OFF_TCP_STATE);
        if tcp_state == ffi::TSI_S_LISTEN {
            let raw_port = read_i32(&sinfo.0, OFF_TCP_LPORT);
            let lport = u16::from_be((raw_port & 0xffff) as u16);
            if lport > 0 {
                ports.insert(lport);
            }
        }
    }

    ports.into_iter().collect()
}

fn read_ps_fallback() -> HashMap<i32, PsFallbackRow> {
    let mut map = HashMap::new();
    let Ok(out) = Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,uid=,%cpu=,rss=,comm="])
        .output()
    else {
        return map;
    };
    if !out.status.success() {
        return map;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(p), Some(pp), Some(u), Some(cpu), Some(rss)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        let Ok(pid) = p.parse::<i32>() else { continue };
        let ppid = pp.parse::<i32>().unwrap_or(0);
        let uid = u.parse::<u32>().unwrap_or(0);
        let cpu_pct = cpu.parse::<f64>().unwrap_or(0.0);
        let rss_kb = rss.parse::<u64>().unwrap_or(0);
        let comm_rest: Vec<&str> = parts.collect();
        let comm_full = comm_rest.join(" ");
        let comm = std::path::Path::new(&comm_full)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or(comm_full);
        map.insert(
            pid,
            PsFallbackRow {
                ppid,
                uid,
                cpu_pct,
                rss_bytes: rss_kb.saturating_mul(1024),
                comm,
            },
        );
    }
    map
}

#[derive(Debug, Default, Clone)]
struct GpuSystemStats {
    device_util_pct: Option<f64>,
    renderer_util_pct: Option<f64>,
    tiler_util_pct: Option<f64>,
    in_use_mem_bytes: Option<u64>,
    alloc_mem_bytes: Option<u64>,
}

fn read_gpu_system_stats() -> GpuSystemStats {
    let Ok(out) = Command::new("/usr/sbin/ioreg")
        .args(["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"])
        .output()
    else {
        return GpuSystemStats::default();
    };
    if !out.status.success() {
        return GpuSystemStats::default();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_gpu_system_stats(&text)
}

fn parse_gpu_system_stats(text: &str) -> GpuSystemStats {
    let mut stats = GpuSystemStats::default();
    for line in text.lines() {
        if !line.contains("\"PerformanceStatistics\"") {
            continue;
        }
        stats.device_util_pct =
            extract_ioreg_num(line, "\"Device Utilization %\"=").map(|v| v as f64);
        stats.renderer_util_pct =
            extract_ioreg_num(line, "\"Renderer Utilization %\"=").map(|v| v as f64);
        stats.tiler_util_pct =
            extract_ioreg_num(line, "\"Tiler Utilization %\"=").map(|v| v as f64);
        stats.in_use_mem_bytes = extract_ioreg_num(line, "\"In use system memory\"=");
        stats.alloc_mem_bytes = extract_ioreg_num(line, "\"Alloc system memory\"=");
        if stats.device_util_pct.is_some() {
            break;
        }
    }
    stats
}

fn read_per_pid_gpu_ns() -> HashMap<i32, u64> {
    let Ok(out) = Command::new("/usr/sbin/ioreg")
        .args(["-r", "-w", "0", "-c", "AGXDeviceUserClient"])
        .output()
    else {
        return HashMap::new();
    };
    if !out.status.success() {
        return HashMap::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_per_pid_gpu_ns(&text)
}

fn parse_per_pid_gpu_ns(text: &str) -> HashMap<i32, u64> {
    let mut map: HashMap<i32, u64> = HashMap::new();
    for block in text.split("+-o AGXDeviceUserClient").skip(1) {
        let Some(pid) = extract_creator_pid(block) else {
            continue;
        };
        let mut total_ns: u64 = 0;
        let mut rest = block;
        const NEEDLE: &str = "\"accumulatedGPUTime\"=";
        while let Some(pos) = rest.find(NEEDLE) {
            let after = &rest[pos + NEEDLE.len()..];
            let digits_end = after
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after.len());
            if let Ok(val) = after[..digits_end].parse::<u64>() {
                total_ns = total_ns.saturating_add(val);
            }
            rest = &after[digits_end..];
        }
        if total_ns > 0 {
            *map.entry(pid).or_insert(0) += total_ns;
        }
    }
    map
}

fn extract_creator_pid(block: &str) -> Option<i32> {
    const NEEDLE: &str = "\"IOUserClientCreator\" = \"pid ";
    let pos = block.find(NEEDLE)?;
    let after = &block[pos + NEEDLE.len()..];
    let end = after.find(|c: char| !c.is_ascii_digit())?;
    after[..end].parse::<i32>().ok()
}

fn extract_ioreg_num(line: &str, needle: &str) -> Option<u64> {
    let pos = line.find(needle)?;
    let after = &line[pos + needle.len()..];
    let end = after
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after.len());
    after[..end].parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_gpu_system_stats() {
        let sample = r#"
  |   "PerformanceStatistics" = {"In use system memory (driver)"=0,"Alloc system memory"=90067091456,"Tiler Utilization %"=3,"Renderer Utilization %"=98,"Device Utilization %"=99,"In use system memory"=65454030848}
"#;
        let stats = parse_gpu_system_stats(sample);
        assert_eq!(stats.device_util_pct, Some(99.0));
        assert_eq!(stats.renderer_util_pct, Some(98.0));
        assert_eq!(stats.tiler_util_pct, Some(3.0));
        assert_eq!(stats.in_use_mem_bytes, Some(65454030848));
        assert_eq!(stats.alloc_mem_bytes, Some(90067091456));
    }

    #[test]
    fn test_parse_per_pid_gpu_ns() {
        let sample = r#"
+-o AGXDeviceUserClient <id 1>
    {
      "AppUsage" = ({"API"="Metal","accumulatedGPUTime"=1000},{"API"="Metal","accumulatedGPUTime"=2500})
      "IOUserClientCreator" = "pid 48219, Python"
    }
+-o AGXDeviceUserClient <id 2>
    {
      "AppUsage" = ({"API"="Metal","accumulatedGPUTime"=500})
      "IOUserClientCreator" = "pid 48219, Python"
    }
"#;
        let map = parse_per_pid_gpu_ns(sample);
        assert_eq!(map.get(&48219), Some(&4000));
    }
}
