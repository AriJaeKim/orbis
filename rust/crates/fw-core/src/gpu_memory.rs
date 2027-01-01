//! Local GPU memory, for display only.
//!
//! The graphics driver can hang, so a background thread asks it and readers only ever
//! copy the last answer. An amount that was not measured is `None`, never `0`.
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    time::{Duration, Instant},
};

const CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(any(windows, test))]
const MAX_ADAPTERS: u32 = 16;

/// Where the answer stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuState {
    #[default]
    Pending,
    TimedOut,
    Unavailable,
    Ready,
}

/// One display adapter. Both amounts are `None` when the driver gave no usable figure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuAdapter {
    pub name: String,
    pub dedicated_bytes: Option<u64>,
    pub shared_bytes: Option<u64>,
    /// A software renderer rather than a graphics card.
    pub software: bool,
}

/// Snapshot shown on the hardware card. `reason` explains every state but `Ready`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuReport {
    pub state: GpuState,
    pub reason: Option<String>,
    pub adapters: Vec<GpuAdapter>,
}

impl GpuReport {
    fn without_adapters(state: GpuState, reason: &str) -> Self {
        Self {
            state,
            reason: Some(reason.to_owned()),
            adapters: Vec::new(),
        }
    }

    fn from_probe(result: Result<Vec<GpuAdapter>, String>) -> Self {
        match result {
            Ok(adapters) if adapters.is_empty() => {
                Self::without_adapters(GpuState::Unavailable, "no graphics adapter was reported")
            }
            Ok(adapters) => Self {
                state: GpuState::Ready,
                reason: None,
                adapters,
            },
            Err(reason) => Self::without_adapters(GpuState::Unavailable, &reason),
        }
    }
}

/// Turn raw driver figures into reportable ones. A 32-bit process truncates them at
/// 4 GiB, and a pair of zeros means the driver answered without measuring.
#[cfg(any(windows, test))]
fn measured(dedicated: u64, shared: u64, pointer_bits: u32) -> (Option<u64>, Option<u64>) {
    if pointer_bits < 64 || (dedicated == 0 && shared == 0) {
        (None, None)
    } else {
        (Some(dedicated), Some(shared))
    }
}

type Probe = Arc<dyn Fn() -> Result<Vec<GpuAdapter>, String> + Send + Sync>;

#[derive(Default)]
struct Cached {
    report: Option<(Instant, GpuReport)>,
    /// Start of the one running probe. A hung probe keeps this set, so a stuck
    /// driver costs one thread rather than one per refresh.
    started: Option<Instant>,
}

struct GpuCache {
    state: Arc<Mutex<Cached>>,
    probe: Probe,
}

fn locked(state: &Mutex<Cached>) -> MutexGuard<'_, Cached> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl GpuCache {
    fn new(probe: Probe) -> Self {
        Self {
            state: Arc::default(),
            probe,
        }
    }

    fn snapshot_at(&self, now: Instant) -> GpuReport {
        let mut cached = locked(&self.state);
        let fresh = cached
            .report
            .as_ref()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) < CACHE_TTL);
        if !fresh && cached.started.is_none() {
            cached.started = Some(now);
            let (state, probe) = (Arc::clone(&self.state), Arc::clone(&self.probe));
            let spawned = std::thread::Builder::new()
                .name("gpu-memory".into())
                .spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| probe()))
                        .unwrap_or_else(|_| Err("the graphics query failed".into()));
                    let mut cached = locked(&state);
                    cached.report = Some((Instant::now(), GpuReport::from_probe(result)));
                    cached.started = None;
                });
            if spawned.is_err() {
                cached.started = None;
                cached.report = Some((
                    now,
                    GpuReport::without_adapters(
                        GpuState::Unavailable,
                        "could not start the graphics query",
                    ),
                ));
            }
        }
        if cached
            .started
            .is_some_and(|at| now.saturating_duration_since(at) >= PROBE_TIMEOUT)
        {
            return GpuReport::without_adapters(
                GpuState::TimedOut,
                "the graphics driver did not answer within 5 seconds",
            );
        }
        match &cached.report {
            Some((_, report)) => report.clone(),
            None => GpuReport::without_adapters(
                GpuState::Pending,
                "still asking the graphics driver",
            ),
        }
    }
}

/// Latest known GPU memory. Returns at once and refreshes in the background.
pub fn gpu_memory() -> GpuReport {
    static CACHE: OnceLock<GpuCache> = OnceLock::new();
    CACHE
        .get_or_init(|| GpuCache::new(Arc::new(probe_adapters)))
        .snapshot_at(Instant::now())
}

#[cfg(not(windows))]
fn probe_adapters() -> Result<Vec<GpuAdapter>, String> {
    Err("GPU memory is only read on Windows".into())
}

#[cfg(windows)]
fn probe_adapters() -> Result<Vec<GpuAdapter>, String> {
    dxgi::adapters()
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "audited FFI module: loads DXGI at run time and calls its COM interfaces")]
mod dxgi {
    use super::{GpuAdapter, MAX_ADAPTERS, measured};
    use std::{ffi::c_void, sync::OnceLock};
    use windows::{
        Win32::Graphics::Dxgi::{
            DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND, IDXGIFactory1,
        },
        core::{GUID, HRESULT, Interface},
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };

    type CreateFactory = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;

    /// Loaded at run time so a machine without DXGI still starts the program, and
    /// only from the system directory so a planted `dxgi.dll` is never used.
    fn create_factory() -> Option<CreateFactory> {
        static ENTRY: OnceLock<Option<CreateFactory>> = OnceLock::new();
        *ENTRY.get_or_init(|| {
            let name: Vec<u16> = "dxgi.dll\0".encode_utf16().collect();
            // SAFETY: `name` is NUL-terminated and the reserved file handle is null.
            let module = unsafe {
                LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
            };
            if module.is_null() {
                return None;
            }
            // SAFETY: `module` was just loaded and is never freed, so it and any
            // address found in it stay valid; the name is NUL-terminated.
            let address =
                unsafe { GetProcAddress(module, c"CreateDXGIFactory1".as_ptr().cast()) }?;
            // SAFETY: the documented signature is `HRESULT (REFIID, void**)`,
            // which `CreateFactory` matches.
            Some(unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateFactory>(address)
            })
        })
    }

    pub(super) fn adapters() -> Result<Vec<GpuAdapter>, String> {
        let create = create_factory().ok_or("this PC has no DXGI graphics interface")?;
        let mut raw = std::ptr::null_mut();
        // SAFETY: the IID is that of `IDXGIFactory1` and `raw` is a live output slot.
        let created = unsafe { create(&IDXGIFactory1::IID, &mut raw) };
        if created.is_err() || raw.is_null() {
            return Err(format!("DXGI could not start ({:#010x})", created.0));
        }
        // SAFETY: the call succeeded, so `raw` is an owned `IDXGIFactory1` reference
        // and this wrapper becomes its only owner.
        let factory = unsafe { IDXGIFactory1::from_raw(raw) };
        let mut found = Vec::new();
        for index in 0..MAX_ADAPTERS {
            // SAFETY: `factory` is a live COM object; any index is allowed.
            let adapter = match unsafe { factory.EnumAdapters1(index) } {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => {
                    return Err(format!("DXGI could not list adapters ({:#010x})", error.code().0));
                }
            };
            // SAFETY: `adapter` is a live COM object and the result is returned by value.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                found.push(GpuAdapter {
                    name: "Unnamed adapter".into(),
                    ..GpuAdapter::default()
                });
                continue;
            };
            let end = desc.Description.iter().position(|unit| *unit == 0);
            let name = String::from_utf16_lossy(&desc.Description[..end.unwrap_or(128)]);
            let (dedicated_bytes, shared_bytes) = measured(
                desc.DedicatedVideoMemory as u64,
                desc.SharedSystemMemory as u64,
                usize::BITS,
            );
            found.push(GpuAdapter {
                name: name.trim().to_owned(),
                dedicated_bytes,
                shared_bytes,
                software: desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
            });
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    fn card() -> GpuAdapter {
        GpuAdapter {
            name: "Card".into(),
            dedicated_bytes: Some(8 << 30),
            shared_bytes: Some(16 << 30),
            software: false,
        }
    }

    fn wait_idle(cache: &GpuCache) {
        let until = Instant::now() + Duration::from_secs(10);
        while locked(&cache.state).started.is_some() {
            assert!(Instant::now() < until, "probe never finished");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn unmeasured_amounts_are_unknown_and_never_zero() {
        assert_eq!(measured(0, 0, 64), (None, None));
        assert_eq!(measured(4 << 30, 8 << 30, 32), (None, None));
        // Integrated graphics really can have no dedicated memory.
        assert_eq!(measured(0, 8 << 30, 64), (Some(0), Some(8 << 30)));
        assert_eq!(MAX_ADAPTERS, 16);
    }

    #[test]
    fn a_hung_driver_times_out_without_blocking_or_piling_up_threads() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let counted = Arc::clone(&calls);
        let cache = GpuCache::new(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = gate.lock().unwrap().recv();
            Ok(vec![card()])
        }));
        let start = Instant::now();
        assert_eq!(cache.snapshot_at(start).state, GpuState::Pending);
        let late = cache.snapshot_at(start + PROBE_TIMEOUT);
        assert_eq!(late.state, GpuState::TimedOut);
        assert!(late.reason.is_some() && late.adapters.is_empty());
        assert_eq!(cache.snapshot_at(start + CACHE_TTL * 3).state, GpuState::TimedOut);
        release.send(()).unwrap();
        wait_idle(&cache);
        assert_eq!(cache.snapshot_at(Instant::now()).adapters, vec![card()]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn answers_are_reused_for_ten_minutes_then_refreshed() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let cache = GpuCache::new(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(vec![card()])
        }));
        cache.snapshot_at(Instant::now());
        wait_idle(&cache);
        let read_at = locked(&cache.state).report.as_ref().unwrap().0;
        cache.snapshot_at(read_at + CACHE_TTL - Duration::from_secs(1));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // The old answer stays on screen while the refresh runs.
        assert_eq!(cache.snapshot_at(read_at + CACHE_TTL).state, GpuState::Ready);
        wait_idle(&cache);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn failures_and_empty_lists_carry_a_reason() {
        for result in [Ok(Vec::new()), Err("no driver".to_owned())] {
            let report = GpuReport::from_probe(result);
            assert_eq!(report.state, GpuState::Unavailable);
            assert!(report.reason.is_some());
        }
        let cache = GpuCache::new(Arc::new(|| panic!("driver")));
        cache.snapshot_at(Instant::now());
        wait_idle(&cache);
        assert_eq!(cache.snapshot_at(Instant::now()).state, GpuState::Unavailable);
    }

    #[cfg(windows)]
    #[test]
    fn the_real_probe_returns_bounded_adapters_or_a_reason() {
        match probe_adapters() {
            Ok(adapters) => assert!(adapters.len() <= MAX_ADAPTERS as usize),
            Err(reason) => assert!(!reason.is_empty()),
        }
    }
}
