//! Windows x64 Win32 API process-tree, memory, CPU, GPU, and machine sampler.
//!
//! Uses `windows-sys` 0.61:
//! - `CreateToolhelp32Snapshot` / `Process32FirstW` / `Process32NextW` for process-tree discovery.
//! - `OpenProcess` + `GetProcessTimes` for `(pid, creation_time)` deduplication and exact CPU
//!   accounting across both live and exited child processes (holding query handles until final
//!   exit times are read).
//! - `K32GetProcessMemoryInfo` with `PROCESS_MEMORY_COUNTERS_EX2` (for `PrivateUsage` +
//!   `PrivateWorkingSetSize`), gracefully falling back to `PROCESS_MEMORY_COUNTERS_EX` on older
//!   Windows builds where `PrivateWorkingSetSize` is unavailable (leaving it `None`).
//! - PDH (`PdhOpenQueryW` + `PdhAddEnglishCounterW` + `PdhCollectQueryData` +
//!   `PdhGetFormattedCounterArrayW`) for per-process `GPU Process Memory(*)\Dedicated Usage` and
//!   `Shared Usage` (localized-Windows safe via English counter names).

use super::{
    MachineInfo, OsSample, ProcessKey, ProcessRole, ProcessSample, ProcessSampler,
    UnattributedProcess, current_utc_timestamp, infer_build_profile, is_bench_related_exe_name,
    is_helper_exe_name,
};
use anyhow::{Context, Result, anyhow};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::ptr;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, FILETIME, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_READ,
    QueryFullProcessImageNameW, TerminateProcess,
};

/// RAII wrapper around a Win32 `HANDLE`.
struct SafeHandle(HANDLE);

impl SafeHandle {
    fn open_process_query(pid: u32) -> Option<Self> {
        // SAFETY: `OpenProcess` is called with read-only query flags and no handle inheritance.
        let handle = unsafe {
            let full = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
            if !full.is_null() {
                full
            } else {
                OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
            }
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for SafeHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `self.0` is an exclusively owned valid Win32 handle.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

type GpuUsage = Option<HashMap<u32, u64>>;

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn query_process_times(handle: HANDLE) -> Option<(u64, u64, u64)> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `handle` is a live handle with query rights and all output pointers are valid.
    let ok = unsafe {
        GetProcessTimes(
            handle,
            &raw mut creation,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    let creation_100ns = filetime_to_u64(creation);
    let exit_100ns = filetime_to_u64(exit);
    let cpu_100ns = filetime_to_u64(kernel).saturating_add(filetime_to_u64(user));
    Some((creation_100ns, exit_100ns, cpu_100ns))
}

fn is_process_alive(handle: HANDLE) -> bool {
    let mut code: u32 = 0;
    // SAFETY: `handle` is valid and `code` is a valid out pointer.
    let ok = unsafe { GetExitCodeProcess(handle, &raw mut code) };
    ok != 0 && code == STILL_ACTIVE as u32
}

fn query_process_image_path(handle: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `handle` is valid, `buf` is writable for `len` UTF-16 code units.
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &raw mut len)
    };
    if ok == 0 || len == 0 {
        return None;
    }
    let os = OsString::from_wide(&buf[..len as usize]);
    Some(os.to_string_lossy().into_owned())
}

#[derive(Debug, Clone, Copy)]
struct ProcessMemReadings {
    private_commit_bytes: u64,
    private_working_set_bytes: Option<u64>,
    working_set_bytes: u64,
    used_ex2: bool,
}

fn query_process_memory(handle: HANDLE) -> Option<ProcessMemReadings> {
    let mut pmc2 = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..PROCESS_MEMORY_COUNTERS_EX2::default()
    };
    // SAFETY: `PROCESS_MEMORY_COUNTERS_EX2` is `#[repr(C)]` with `PROCESS_MEMORY_COUNTERS` as its
    // exact prefix and `cb` is set to the exact struct size as required by Win32.
    let ok2 = unsafe {
        K32GetProcessMemoryInfo(
            handle,
            (&raw mut pmc2).cast::<PROCESS_MEMORY_COUNTERS>(),
            pmc2.cb,
        )
    };
    if ok2 != 0 {
        return Some(ProcessMemReadings {
            private_commit_bytes: pmc2.PrivateUsage as u64,
            private_working_set_bytes: Some(pmc2.PrivateWorkingSetSize as u64),
            working_set_bytes: pmc2.WorkingSetSize as u64,
            used_ex2: true,
        });
    }

    let mut pmc1 = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..PROCESS_MEMORY_COUNTERS_EX::default()
    };
    // SAFETY: `PROCESS_MEMORY_COUNTERS_EX` is `#[repr(C)]` with `PROCESS_MEMORY_COUNTERS` as its
    // exact prefix and `cb` is set to the exact struct size.
    let ok1 = unsafe {
        K32GetProcessMemoryInfo(
            handle,
            (&raw mut pmc1).cast::<PROCESS_MEMORY_COUNTERS>(),
            pmc1.cb,
        )
    };
    if ok1 != 0 {
        return Some(ProcessMemReadings {
            private_commit_bytes: pmc1.PrivateUsage as u64,
            private_working_set_bytes: None,
            working_set_bytes: pmc1.WorkingSetSize as u64,
            used_ex2: false,
        });
    }
    None
}

#[derive(Debug, Clone)]
struct SnapshotEntry {
    pid: u32,
    parent_pid: u32,
    exe_name: String,
}

fn wide_zstr_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    OsString::from_wide(&slice[..end])
        .to_string_lossy()
        .into_owned()
}

fn enumerate_processes() -> Result<Vec<SnapshotEntry>> {
    // SAFETY: `TH32CS_SNAPPROCESS` with pid 0 enumerates all processes.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(anyhow!(
            "CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS) failed"
        ));
    }
    let snapshot = SafeHandle(raw);

    let mut entries = Vec::with_capacity(256);
    let mut pe = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    // SAFETY: `snapshot` is valid and `pe.dwSize` is initialized.
    let mut ok = unsafe { Process32FirstW(snapshot.raw(), &raw mut pe) };
    while ok != 0 {
        entries.push(SnapshotEntry {
            pid: pe.th32ProcessID,
            parent_pid: pe.th32ParentProcessID,
            exe_name: wide_zstr_to_string(&pe.szExeFile),
        });
        pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: `snapshot` is valid and `pe.dwSize` is initialized.
        ok = unsafe { Process32NextW(snapshot.raw(), &raw mut pe) };
    }
    Ok(entries)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsString::from(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Parses a Windows PDH GPU Process Memory instance name like
/// `pid_12345_luid_0x00000000_0x00012345_phys_0` into its PID (`12345`).
pub(crate) fn parse_pdh_gpu_instance_pid(instance_name: &str) -> Option<u32> {
    let rest = instance_name
        .strip_prefix("pid_")
        .or_else(|| instance_name.strip_prefix("PID_"))?;
    let digits = rest.split('_').next()?;
    digits.parse::<u32>().ok()
}

/// PDH query holder for `\GPU Process Memory(*)\Dedicated Usage` and `Shared Usage`.
struct PdhGpuMonitor {
    query: PDH_HQUERY,
    dedicated: PDH_HCOUNTER,
    shared: PDH_HCOUNTER,
}

impl PdhGpuMonitor {
    fn try_open() -> Result<Self> {
        let mut query: PDH_HQUERY = ptr::null_mut();
        // SAFETY: `PdhOpenQueryW` initializes `query` on success (`ERROR_SUCCESS`).
        let status = unsafe { PdhOpenQueryW(ptr::null(), 0, &raw mut query) };
        if status != ERROR_SUCCESS || query.is_null() {
            return Err(anyhow!("PdhOpenQueryW failed with status 0x{status:08x}"));
        }

        let dedicated_path = to_wide_null(r"\GPU Process Memory(*)\Dedicated Usage");
        let shared_path = to_wide_null(r"\GPU Process Memory(*)\Shared Usage");
        let mut dedicated: PDH_HCOUNTER = ptr::null_mut();
        let mut shared: PDH_HCOUNTER = ptr::null_mut();

        // SAFETY: `query` is open and counter paths are valid NUL-terminated UTF-16 strings.
        let s1 =
            unsafe { PdhAddEnglishCounterW(query, dedicated_path.as_ptr(), 0, &raw mut dedicated) };
        let s2 = unsafe { PdhAddEnglishCounterW(query, shared_path.as_ptr(), 0, &raw mut shared) };

        if s1 != ERROR_SUCCESS || s2 != ERROR_SUCCESS {
            // SAFETY: `query` is open and must be closed before returning error.
            unsafe {
                PdhCloseQuery(query);
            }
            return Err(anyhow!(
                "PdhAddEnglishCounterW for GPU Process Memory failed (dedicated=0x{s1:08x}, shared=0x{s2:08x})"
            ));
        }

        // Prime initial PDH collection.
        // SAFETY: `query` is valid and open.
        let _ = unsafe { PdhCollectQueryData(query) };

        Ok(Self {
            query,
            dedicated,
            shared,
        })
    }

    /// Collects per-PID `(dedicated_bytes, shared_bytes)` maps.
    /// Returns `(dedicated_map, shared_map)` where `None` indicates PDH collection failed.
    fn collect(&mut self) -> (GpuUsage, GpuUsage) {
        // SAFETY: `self.query` is a valid open PDH query handle.
        let status = unsafe { PdhCollectQueryData(self.query) };
        if status != ERROR_SUCCESS {
            return (None, None);
        }
        let dedicated = read_pdh_counter_by_pid(self.dedicated);
        let shared = read_pdh_counter_by_pid(self.shared);
        (dedicated, shared)
    }
}

impl Drop for PdhGpuMonitor {
    fn drop(&mut self) {
        if !self.query.is_null() {
            // SAFETY: `self.query` is exclusively owned by `self`.
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
}

fn read_pdh_counter_by_pid(counter: PDH_HCOUNTER) -> Option<HashMap<u32, u64>> {
    let mut buf_size: u32 = 0;
    let mut item_count: u32 = 0;
    // SAFETY: probing required buffer size with null output pointer is documented PDH usage.
    let probe = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_LARGE,
            &raw mut buf_size,
            &raw mut item_count,
            ptr::null_mut(),
        )
    };
    if probe == ERROR_SUCCESS {
        return Some(HashMap::new());
    }
    if probe != PDH_MORE_DATA || buf_size == 0 {
        return None;
    }

    let words = (buf_size as usize).div_ceil(size_of::<u64>());
    let mut aligned_buf = vec![0u64; words];
    let mut actual_buf_size = (aligned_buf.len() * size_of::<u64>()) as u32;
    item_count = 0;

    // SAFETY: `aligned_buf` is 8-byte aligned (>= align_of::<PDH_FMT_COUNTERVALUE_ITEM_W>()) and
    // has capacity `actual_buf_size` bytes >= `buf_size`.
    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_LARGE,
            &raw mut actual_buf_size,
            &raw mut item_count,
            aligned_buf
                .as_mut_ptr()
                .cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }

    let mut per_pid: HashMap<u32, u64> = HashMap::new();
    let max_items = aligned_buf.len() * size_of::<u64>() / size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    let count = (item_count as usize).min(max_items);

    // SAFETY: PDH initialized `count` valid `PDH_FMT_COUNTERVALUE_ITEM_W` structs in `aligned_buf`.
    let items = unsafe {
        std::slice::from_raw_parts(
            aligned_buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
            count,
        )
    };

    for item in items {
        let cstatus = item.FmtValue.CStatus;
        if cstatus != PDH_CSTATUS_VALID_DATA && cstatus != PDH_CSTATUS_NEW_DATA {
            continue;
        }
        if item.szName.is_null() {
            continue;
        }
        // SAFETY: `szName` is a NUL-terminated UTF-16 string stored inside `aligned_buf`.
        let name = unsafe {
            let mut len = 0usize;
            while *item.szName.add(len) != 0 && len < 1024 {
                len += 1;
            }
            OsString::from_wide(std::slice::from_raw_parts(item.szName, len))
                .to_string_lossy()
                .into_owned()
        };
        if let Some(pid) = parse_pdh_gpu_instance_pid(&name) {
            // SAFETY: we requested `PDH_FMT_LARGE`, so `largeValue` is the active union field.
            let raw_val = unsafe { item.FmtValue.Anonymous.largeValue };
            if raw_val > 0 {
                *per_pid.entry(pid).or_insert(0) += raw_val as u64;
            }
        }
    }

    Some(per_pid)
}

struct TrackedProcess {
    key: ProcessKey,
    parent_pid: u32,
    exe_name: String,
    image_path: Option<String>,
    role: ProcessRole,
    handle: Option<SafeHandle>,
    alive: bool,
    last_cpu_100ns: u64,
}

/// Real Windows process-tree sampler.
pub struct WindowsProcessSampler {
    self_pid: u32,
    host_key: ProcessKey,
    tracked: HashMap<ProcessKey, TrackedProcess>,
    observed: BTreeMap<ProcessKey, String>,
    gpu_monitor: Option<PdhGpuMonitor>,
    gpu_init_note: Option<String>,
    ex2_fallback_noted: bool,
}

impl WindowsProcessSampler {
    /// Initializes the sampler bound to the exact `(host_pid, creation_time)` root process.
    pub fn new(host_pid: u32) -> Result<Self> {
        // SAFETY: `GetCurrentProcessId` has no preconditions.
        let self_pid = unsafe { GetCurrentProcessId() };
        let handle = SafeHandle::open_process_query(host_pid)
            .ok_or_else(|| anyhow!("failed to open host process PID {host_pid} for query"))?;
        let (creation_100ns, _exit, cpu_100ns) = query_process_times(handle.raw())
            .ok_or_else(|| anyhow!("GetProcessTimes failed for host process PID {host_pid}"))?;
        let image_path = query_process_image_path(handle.raw());
        let exe_name = image_path
            .as_deref()
            .and_then(|p| Path::new(p).file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("pid-{host_pid}"));

        let host_key = ProcessKey {
            pid: host_pid,
            creation_time_100ns: creation_100ns,
        };
        let mut tracked = HashMap::new();
        tracked.insert(
            host_key,
            TrackedProcess {
                key: host_key,
                parent_pid: self_pid,
                exe_name: exe_name.clone(),
                image_path,
                role: ProcessRole::Host,
                handle: Some(handle),
                alive: true,
                last_cpu_100ns: cpu_100ns,
            },
        );
        let mut observed = BTreeMap::new();
        observed.insert(host_key, exe_name);

        let (gpu_monitor, gpu_init_note) = match PdhGpuMonitor::try_open() {
            Ok(mon) => (Some(mon), None),
            Err(err) => (None, Some(format!("GPU PDH unavailable: {err}"))),
        };

        Ok(Self {
            self_pid,
            host_key,
            tracked,
            observed,
            gpu_monitor,
            gpu_init_note,
            ex2_fallback_noted: false,
        })
    }

    fn discover_and_refresh(&mut self) -> Result<Vec<UnattributedProcess>> {
        let entries = enumerate_processes().context("process snapshot failed")?;
        let entry_by_pid: HashMap<u32, &SnapshotEntry> =
            entries.iter().map(|e| (e.pid, e)).collect();

        // First update liveness and CPU time of all previously tracked processes.
        let mut active_parent_times: HashMap<u32, u64> = HashMap::new();
        for proc in self.tracked.values_mut() {
            if !proc.alive {
                continue;
            }
            if let Some(handle) = proc.handle.as_ref() {
                if let Some((_created, exit_100ns, cpu_100ns)) = query_process_times(handle.raw()) {
                    proc.last_cpu_100ns = proc.last_cpu_100ns.max(cpu_100ns);
                    if exit_100ns != 0 || !is_process_alive(handle.raw()) {
                        proc.alive = false;
                        proc.handle = None;
                        continue;
                    }
                } else if !is_process_alive(handle.raw()) {
                    proc.alive = false;
                    proc.handle = None;
                    continue;
                }
                active_parent_times.insert(proc.key.pid, proc.key.creation_time_100ns);
            } else {
                proc.alive = false;
            }
        }

        // Fixed-point discovery of descendant processes (handles host -> child -> grandchild).
        loop {
            let mut added_any = false;
            for entry in &entries {
                if entry.pid == self.self_pid
                    || entry.pid == 0
                    || active_parent_times.contains_key(&entry.pid)
                {
                    continue;
                }
                let Some(&parent_creation) = active_parent_times.get(&entry.parent_pid) else {
                    continue;
                };
                // Skip if we already track a live process with this PID and matching creation time.
                let Some(handle) = SafeHandle::open_process_query(entry.pid) else {
                    continue;
                };
                let Some((creation_100ns, exit_100ns, cpu_100ns)) =
                    query_process_times(handle.raw())
                else {
                    continue;
                };
                // Guard against Windows PID reuse: a genuine child must be created at or after its
                // parent.
                if creation_100ns < parent_creation {
                    continue;
                }
                let key = ProcessKey {
                    pid: entry.pid,
                    creation_time_100ns: creation_100ns,
                };
                if self.tracked.contains_key(&key) {
                    continue;
                }
                let alive = exit_100ns == 0 && is_process_alive(handle.raw());
                let image_path = query_process_image_path(handle.raw());
                let role = if is_helper_exe_name(&entry.exe_name) {
                    ProcessRole::Helper
                } else {
                    ProcessRole::Child
                };
                self.observed.insert(key, entry.exe_name.clone());
                self.tracked.insert(
                    key,
                    TrackedProcess {
                        key,
                        parent_pid: entry.parent_pid,
                        exe_name: entry.exe_name.clone(),
                        image_path,
                        role,
                        handle: if alive { Some(handle) } else { None },
                        alive,
                        last_cpu_100ns: cpu_100ns,
                    },
                );
                if alive {
                    active_parent_times.insert(entry.pid, creation_100ns);
                    added_any = true;
                }
            }
            if !added_any {
                break;
            }
        }

        // Refresh exe_name for host from snapshot if available.
        if let Some(host_proc) = self.tracked.get_mut(&self.host_key)
            && let Some(entry) = entry_by_pid.get(&self.host_key.pid)
        {
            host_proc.exe_name = entry.exe_name.clone();
        }

        // Detect any unattributed sibling `html-gallery` or `gpui-html-script-host` processes.
        let owned_live_pids: HashSet<u32> = self
            .tracked
            .values()
            .filter(|p| p.alive)
            .map(|p| p.key.pid)
            .collect();
        let mut unattributed = Vec::new();
        for entry in &entries {
            if entry.pid == self.self_pid || owned_live_pids.contains(&entry.pid) {
                continue;
            }
            if is_bench_related_exe_name(&entry.exe_name) {
                unattributed.push(UnattributedProcess {
                    pid: entry.pid,
                    parent_pid: entry.parent_pid,
                    exe_name: entry.exe_name.clone(),
                    reason: "matching host/helper process outside benchmark process tree"
                        .to_owned(),
                });
            }
        }

        Ok(unattributed)
    }
}

impl ProcessSampler for WindowsProcessSampler {
    fn sample(&mut self, elapsed_ms: u64) -> Result<OsSample> {
        let unattributed = self.discover_and_refresh()?;

        let (gpu_dedicated_map, gpu_shared_map) = match self.gpu_monitor.as_mut() {
            Some(mon) => mon.collect(),
            None => (None, None),
        };

        let mut notes = Vec::new();
        if let Some(note) = &self.gpu_init_note {
            notes.push(note.clone());
        } else if gpu_dedicated_map.is_none() || gpu_shared_map.is_none() {
            notes.push("PDH GPU Process Memory collection returned no data".to_owned());
        }

        let mut host_alive = false;
        let mut host_commit: Option<u64> = None;
        let mut helper_commit_sum: u64 = 0;
        let mut helper_commit_all_known = true;
        let mut total_commit_sum: u64 = 0;
        let mut total_commit_all_known = true;
        let mut pws_sum: u64 = 0;
        let mut pws_all_known = true;
        let mut ws_sum: u64 = 0;
        let mut ws_all_known = true;
        let mut gpu_ded_sum: u64 = 0;
        let mut gpu_ded_known = true;
        let mut gpu_shared_known = true;
        let mut gpu_shared_sum: u64 = 0;
        let mut live_helper_processes = 0usize;
        let mut live_child_processes = 0usize;
        let mut cumulative_cpu_100ns: u64 = 0;
        let mut processes = Vec::with_capacity(self.tracked.len());

        let mut keys: Vec<ProcessKey> = self.tracked.keys().copied().collect();
        keys.sort_unstable();

        for key in keys {
            let proc = &self.tracked[&key];
            cumulative_cpu_100ns = cumulative_cpu_100ns.saturating_add(proc.last_cpu_100ns);

            if !proc.alive {
                processes.push(ProcessSample {
                    key: proc.key,
                    parent_pid: proc.parent_pid,
                    exe_name: proc.exe_name.clone(),
                    image_path: proc.image_path.clone(),
                    role: proc.role,
                    alive: false,
                    private_commit_bytes: None,
                    private_working_set_bytes: None,
                    working_set_bytes: None,
                    gpu_dedicated_bytes: None,
                    gpu_shared_bytes: None,
                    total_cpu_100ns: proc.last_cpu_100ns,
                });
                continue;
            }

            if proc.role == ProcessRole::Host {
                host_alive = true;
            } else {
                live_child_processes += 1;
                if proc.role == ProcessRole::Helper {
                    live_helper_processes += 1;
                }
            }

            let mem = proc
                .handle
                .as_ref()
                .and_then(|h| query_process_memory(h.raw()));
            if mem.is_none()
                && proc.role != ProcessRole::Host
                && proc
                    .handle
                    .as_ref()
                    .is_none_or(|h| !is_process_alive(h.raw()))
            {
                // Child exited concurrently mid-sample; do not count its memory or fail totals.
                live_child_processes = live_child_processes.saturating_sub(1);
                if proc.role == ProcessRole::Helper {
                    live_helper_processes = live_helper_processes.saturating_sub(1);
                }
                processes.push(ProcessSample {
                    key: proc.key,
                    parent_pid: proc.parent_pid,
                    exe_name: proc.exe_name.clone(),
                    image_path: proc.image_path.clone(),
                    role: proc.role,
                    alive: false,
                    private_commit_bytes: None,
                    private_working_set_bytes: None,
                    working_set_bytes: None,
                    gpu_dedicated_bytes: None,
                    gpu_shared_bytes: None,
                    total_cpu_100ns: proc.last_cpu_100ns,
                });
                continue;
            }
            if let Some(m) = mem {
                if !m.used_ex2 && !self.ex2_fallback_noted {
                    self.ex2_fallback_noted = true;
                    notes.push(
                        "PROCESS_MEMORY_COUNTERS_EX2 unsupported; fell back to EX (PrivateWorkingSetSize=null)"
                            .to_owned(),
                    );
                }
                total_commit_sum = total_commit_sum.saturating_add(m.private_commit_bytes);
                ws_sum = ws_sum.saturating_add(m.working_set_bytes);
                match m.private_working_set_bytes {
                    Some(v) => pws_sum = pws_sum.saturating_add(v),
                    None => pws_all_known = false,
                }
                if proc.role == ProcessRole::Host {
                    host_commit = Some(m.private_commit_bytes);
                } else if proc.role == ProcessRole::Helper {
                    helper_commit_sum = helper_commit_sum.saturating_add(m.private_commit_bytes);
                }
            } else {
                total_commit_all_known = false;
                pws_all_known = false;
                ws_all_known = false;
                if proc.role == ProcessRole::Helper {
                    helper_commit_all_known = false;
                }
                notes.push(format!(
                    "GetProcessMemoryInfo failed for live PID {} ({})",
                    proc.key.pid, proc.exe_name
                ));
            }

            let proc_gpu_ded = gpu_dedicated_map
                .as_ref()
                .and_then(|m| m.get(&proc.key.pid).copied());
            let proc_gpu_shared = gpu_shared_map
                .as_ref()
                .and_then(|m| m.get(&proc.key.pid).copied());
            gpu_ded_known &= proc_gpu_ded.is_some();
            gpu_shared_known &= proc_gpu_shared.is_some();
            if let Some(v) = proc_gpu_ded {
                gpu_ded_sum = gpu_ded_sum.saturating_add(v);
            }
            if let Some(v) = proc_gpu_shared {
                gpu_shared_sum = gpu_shared_sum.saturating_add(v);
            }

            processes.push(ProcessSample {
                key: proc.key,
                parent_pid: proc.parent_pid,
                exe_name: proc.exe_name.clone(),
                image_path: proc.image_path.clone(),
                role: proc.role,
                alive: true,
                private_commit_bytes: mem.map(|m| m.private_commit_bytes),
                private_working_set_bytes: mem.and_then(|m| m.private_working_set_bytes),
                working_set_bytes: mem.map(|m| m.working_set_bytes),
                gpu_dedicated_bytes: proc_gpu_ded,
                gpu_shared_bytes: proc_gpu_shared,
                total_cpu_100ns: proc.last_cpu_100ns,
            });
        }

        let live_any = host_alive || live_child_processes > 0;
        let total_private_commit_bytes = if live_any && total_commit_all_known {
            Some(total_commit_sum)
        } else {
            None
        };
        let helper_private_commit_bytes = if live_helper_processes == 0 {
            Some(0)
        } else if helper_commit_all_known {
            Some(helper_commit_sum)
        } else {
            None
        };
        let private_working_set_bytes = if live_any && pws_all_known {
            Some(pws_sum)
        } else {
            None
        };
        let working_set_bytes = if live_any && ws_all_known {
            Some(ws_sum)
        } else {
            None
        };
        let gpu_dedicated_bytes = if live_any && gpu_ded_known {
            Some(gpu_ded_sum)
        } else {
            None
        };
        let gpu_shared_bytes = if live_any && gpu_shared_known {
            Some(gpu_shared_sum)
        } else {
            None
        };

        Ok(OsSample {
            elapsed_ms,
            host_alive,
            host_private_commit_bytes: host_commit,
            helper_private_commit_bytes,
            total_private_commit_bytes,
            private_working_set_bytes,
            working_set_bytes,
            gpu_dedicated_bytes,
            gpu_shared_bytes,
            live_helper_processes,
            live_child_processes,
            cumulative_cpu_100ns,
            processes,
            unattributed,
            notes,
        })
    }

    fn live_helper_pids(&mut self) -> Vec<u32> {
        let _ = self.discover_and_refresh();
        let mut pids: Vec<u32> = self
            .tracked
            .values()
            .filter(|p| p.alive && p.role == ProcessRole::Helper)
            .map(|p| p.key.pid)
            .collect();
        pids.sort_unstable();
        pids
    }

    fn force_kill_pid(&mut self, pid: u32) -> Result<()> {
        if pid == self.host_key.pid || pid == self.self_pid {
            return Err(anyhow!(
                "refusing to force-kill root host or html-bench PID {pid}"
            ));
        }
        // SAFETY: `OpenProcess` with `PROCESS_TERMINATE` on a verified child helper PID.
        let handle = unsafe {
            OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(anyhow!("OpenProcess(PROCESS_TERMINATE, {pid}) failed"));
        }
        let guard = SafeHandle(handle);
        let (creation_time_100ns, exit, _) = query_process_times(guard.raw())
            .ok_or_else(|| anyhow!("cannot verify helper creation time"))?;
        let key = ProcessKey {
            pid,
            creation_time_100ns,
        };
        if exit != 0
            || !self
                .tracked
                .get(&key)
                .is_some_and(|p| p.alive && p.role == ProcessRole::Helper)
        {
            return Err(anyhow!("helper identity changed before fault injection"));
        }
        // SAFETY: the query and termination use the same verified child handle.
        let ok = unsafe { TerminateProcess(guard.raw(), 1) };
        if ok == 0 {
            return Err(anyhow!("TerminateProcess({pid}) failed"));
        }
        Ok(())
    }

    fn observed_processes(&self) -> BTreeMap<ProcessKey, String> {
        self.observed.clone()
    }
}

/// Binds a spawned child process to an anonymous Windows Job Object with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so the host and all its helpers are automatically reaped
/// if `html-bench` terminates unexpectedly.
pub fn bind_kill_on_close_job(child: &Child) -> Result<OwnedHandle> {
    // SAFETY: unnamed job object with default security attributes; live handles passed to Win32.
    unsafe {
        let raw = CreateJobObjectW(ptr::null(), ptr::null());
        if raw.is_null() {
            return Err(anyhow!("CreateJobObjectW failed"));
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok_set = SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok_set == 0 {
            return Err(anyhow!("SetInformationJobObject(KILL_ON_JOB_CLOSE) failed"));
        }
        let ok_assign = AssignProcessToJobObject(raw, child.as_raw_handle());
        if ok_assign == 0 {
            return Err(anyhow!("AssignProcessToJobObject failed"));
        }
        Ok(job)
    }
}

/// Collects Windows OS, CPU, RAM, GPU, display, and build metadata for Section 1 of the report.
pub fn collect_machine_info(host_binary: &Path) -> MachineInfo {
    let mut sys_info = SYSTEM_INFO::default();
    // SAFETY: `sys_info` is a valid out pointer.
    unsafe {
        GetSystemInfo(&raw mut sys_info);
    }
    let logical_cores = sys_info.dwNumberOfProcessors.max(1);

    let mut mem_status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..MEMORYSTATUSEX::default()
    };
    // SAFETY: `mem_status.dwLength` is initialized to the exact struct size.
    let total_ram_bytes = if unsafe { GlobalMemoryStatusEx(&raw mut mem_status) } != 0 {
        Some(mem_status.ullTotalPhys)
    } else {
        None
    };

    let (os_version, cpu_model, gpu_info, display_info) = probe_windows_cim_details();
    let git_commit = probe_git_commit().unwrap_or_else(|| "无 Git 仓库 / 未采集".to_owned());

    let script_host_candidate = host_binary
        .parent()
        .map(|dir| dir.join("gpui-html-script-host.exe"));
    let script_host_present = script_host_candidate.as_ref().is_some_and(|p| p.is_file());

    MachineInfo {
        build_inputs_clean: probe_build_inputs(),
        host_sha256: file_digest(host_binary),
        script_host_sha256: script_host_candidate.as_deref().and_then(file_digest),
        os_version,
        architecture: std::env::consts::ARCH.to_owned(),
        cpu_model,
        logical_cores,
        total_ram_bytes,
        gpu_info,
        rust_allocator: "system (default Rust allocator)".to_owned(),
        git_commit,
        host_binary_path: host_binary.display().to_string(),
        host_build_profile: infer_build_profile(host_binary),
        script_host_present,
        script_host_path: script_host_candidate.map(|p| p.display().to_string()),
        display_info,
        collected_at_utc: current_utc_timestamp(),
    }
}

fn probe_windows_cim_details() -> (String, String, String, String) {
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$os = Get-CimInstance Win32_OperatingSystem | Select-Object -First 1
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$gpus = Get-CimInstance Win32_VideoController | ForEach-Object { "$($_.Name) (driver $($_.DriverVersion), $($_.CurrentHorizontalResolution)x$($_.CurrentVerticalResolution))" }
$obj = [PSCustomObject]@{
  os = if ($os) { "$($os.Caption) $($os.Version) (Build $($os.BuildNumber))" } else { 'Windows (CIM unavailable)' }
  cpu = if ($cpu) { "$($cpu.Name)".Trim() } else { 'unknown' }
  gpu = if ($gpus) { ($gpus -join '; ') } else { 'unknown' }
  display = if ($gpus) { ($gpus -join '; ') } else { 'unknown' }
}
$obj | ConvertTo-Json -Compress
"#;

    for shell in ["pwsh", "powershell"] {
        let output = Command::new(shell)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output();
        if let Ok(out) = output
            && out.status.success()
            && let Ok(text) = String::from_utf8(out.stdout)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(text.trim())
        {
            let os = val
                .get("os")
                .and_then(|v| v.as_str())
                .unwrap_or("Windows")
                .to_owned();
            let cpu = val
                .get("cpu")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_owned();
            let gpu = val
                .get("gpu")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_owned();
            let display = val
                .get("display")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_owned();
            return (os, cpu, gpu, display);
        }
    }

    (
        "Windows x64 (CIM probe unavailable)".to_owned(),
        "unknown".to_owned(),
        "unknown".to_owned(),
        "unknown".to_owned(),
    )
}

fn file_digest(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut source = std::fs::File::open(path).ok()?;
    let mut digest = Sha256::new();
    std::io::copy(&mut source, &mut digest).ok()?;
    Some(format!("{:x}", digest.finalize()))
}

/// Documentation-only edits do not affect the build. Never print changed file paths.
fn probe_build_inputs() -> Option<bool> {
    let out = Command::new("git")
        .args([
            "status",
            "--porcelain",
            "--untracked-files=normal",
            "--",
            ":(top)Cargo.toml",
            ":(top)Cargo.lock",
            ":(top).cargo",
            ":(top)crates",
            ":(top)examples/html-gallery",
            ":(top)tools/html-bench",
            ":(top)fixtures/html",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout.is_empty())
}

fn probe_git_commit() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let hash = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    if hash.is_empty() { None } else { Some(hash) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pdh_gpu_instance_names() {
        assert_eq!(
            parse_pdh_gpu_instance_pid("pid_12345_luid_0x00000000_0x00010539_phys_0"),
            Some(12345)
        );
        assert_eq!(parse_pdh_gpu_instance_pid("PID_99_luid_0_phys_0"), Some(99));
        assert_eq!(parse_pdh_gpu_instance_pid("_Total"), None);
        assert_eq!(parse_pdh_gpu_instance_pid("pid_notanumber_luid_0"), None);
    }

    #[test]
    fn samples_current_process_memory_and_times() {
        // SAFETY: `GetCurrentProcessId` is always safe to call.
        let pid = unsafe { GetCurrentProcessId() };
        let handle = SafeHandle::open_process_query(pid)
            .expect("current process should be openable for query");
        let (created, exit_time, _cpu) =
            query_process_times(handle.raw()).expect("GetProcessTimes should succeed on self");
        assert!(created > 0);
        assert_eq!(exit_time, 0);
        assert!(is_process_alive(handle.raw()));

        let mem = query_process_memory(handle.raw())
            .expect("K32GetProcessMemoryInfo should succeed on self");
        assert!(mem.private_commit_bytes > 0);
        assert!(mem.working_set_bytes > 0);
    }
}
