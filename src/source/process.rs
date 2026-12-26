pub trait PidChecker: Send + Sync {
    fn is_alive(&self, pid: u32, proc_start: Option<u64>) -> bool;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OsPidChecker;

impl PidChecker for OsPidChecker {
    #[allow(clippy::cast_possible_wrap)]
    fn is_alive(&self, pid: u32, proc_start: Option<u64>) -> bool {
        if let Some(start) = proc_start {
            if let Some(actual_start) = process_start_secs(pid) {
                let expected_secs = if start > 100_000_000_000 {
                    start / 1000
                } else {
                    start
                };
                return (expected_secs as i64 - actual_start as i64).abs() <= 5;
            }
            return false;
        }
        let res = unsafe { libc::kill(pid as i32, 0) };
        res == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
fn process_start_secs(pid: u32) -> Option<u64> {
    #[repr(C)]
    struct ProcBsdInfo {
        pbi_flags: u32,
        pbi_status: u32,
        pbi_xstatus: u32,
        pbi_pid: u32,
        pbi_ppid: u32,
        pbi_uid: u32,
        pbi_gid: u32,
        pbi_ruid: u32,
        pbi_rgid: u32,
        pbi_svuid: u32,
        pbi_svgid: u32,
        rfu_1: u32,
        pbi_comm: [u8; 16],
        pbi_name: [u8; 32],
        pbi_nfiles: u32,
        pbi_pgid: u32,
        pbi_pjobc: u32,
        e_tdev: u32,
        e_tpgid: u32,
        pbi_nice: i32,
        pbi_start_tvsec: u64,
        pbi_start_tvusec: u64,
    }

    unsafe extern "C" {
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut std::ffi::c_void,
            buffersize: i32,
        ) -> i32;
    }

    const PROC_PIDTBSDINFO: i32 = 3;
    const PROC_PIDTBSDINFO_SIZE: usize = std::mem::size_of::<ProcBsdInfo>();

    let mut info: std::mem::MaybeUninit<ProcBsdInfo> = std::mem::MaybeUninit::uninit();
    let ret = unsafe {
        proc_pidinfo(
            pid as i32,
            PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast::<std::ffi::c_void>(),
            PROC_PIDTBSDINFO_SIZE as i32,
        )
    };

    if ret == PROC_PIDTBSDINFO_SIZE as i32 {
        let info = unsafe { info.assume_init() };
        Some(info.pbi_start_tvsec)
    } else {
        None
    }
}

#[derive(Debug, Default, Clone)]
pub struct MockPidChecker {
    alive_pids: std::collections::HashMap<u32, Option<u64>>,
}

impl MockPidChecker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            alive_pids: std::collections::HashMap::new(),
        }
    }

    pub fn add_pid(&mut self, pid: u32, proc_start: Option<u64>) {
        self.alive_pids.insert(pid, proc_start);
    }
}

impl PidChecker for MockPidChecker {
    #[allow(clippy::cast_possible_wrap)]
    fn is_alive(&self, pid: u32, proc_start: Option<u64>) -> bool {
        if let Some(expected_start) = self.alive_pids.get(&pid) {
            match (expected_start, proc_start) {
                (Some(expected), Some(actual)) => {
                    let exp_s = if *expected > 100_000_000_000 {
                        *expected / 1000
                    } else {
                        *expected
                    };
                    let act_s = if actual > 100_000_000_000 {
                        actual / 1000
                    } else {
                        actual
                    };
                    (exp_s as i64 - act_s as i64).abs() <= 5
                }
                _ => true,
            }
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_running_process_matches_its_own_start_time() {
        let pid = std::process::id();
        let start = process_start_secs(pid).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert!(start <= now && now - start < 3_600);
        assert!(OsPidChecker.is_alive(pid, Some(start)));
        assert!(OsPidChecker.is_alive(pid, Some(start * 1000)));
        assert!(!OsPidChecker.is_alive(pid, Some(start - 600)));
    }
}
