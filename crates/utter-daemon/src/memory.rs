//! Memory readings and the memory policy.
//!
//! Readings: the worker's physical footprint (`proc_pid_rusage`) and macOS's memory
//! pressure (`kern.memorystatus_vm_pressure_level`). This is the only module with
//! `unsafe`; each call has a SAFETY note.
//!
//! Policy (product design §8 and §17c, Q14 and M4-e):
//! - over the hard limit: end the worker at once, even mid-job (runaway protection);
//! - over the target: one log line per worker, nothing else;
//! - critical pressure: unload now if idle, after the job if busy; also with unloading
//!   off. Once pressure drops below critical and unloading is off, load again, once;
//! - warning (this Mac's normal state): only logged.

#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use utter_core::logfile::LogEvent;

/// macOS's memory pressure level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressure {
    /// Level 1.
    Normal,
    /// Level 2.
    Warning,
    /// Level 4.
    Critical,
    /// Could not be read, or a level not known to utter.
    Unknown,
}

impl Pressure {
    fn from_level(level: i32) -> Pressure {
        match level {
            1 => Pressure::Normal,
            2 => Pressure::Warning,
            4 => Pressure::Critical,
            _ => Pressure::Unknown,
        }
    }

    /// The level's fixed name, for the log and health.
    pub fn as_str(self) -> &'static str {
        match self {
            Pressure::Normal => "normal",
            Pressure::Warning => "warning",
            Pressure::Critical => "critical",
            Pressure::Unknown => "unknown",
        }
    }
}

/// Reads macOS's memory pressure level.
pub fn pressure() -> Pressure {
    #[cfg(target_os = "macos")]
    {
        let mut level: libc::c_int = 0;
        let mut len: libc::size_t = std::mem::size_of::<libc::c_int>();
        // SAFETY: the name is a NUL-terminated literal; `level` and `len` are valid,
        // writable and live for the call, and `len` holds `level`'s size, so the kernel
        // writes at most that many bytes. No new value is set (null, 0).
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                (&raw mut level).cast(),
                &raw mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 && len == std::mem::size_of::<libc::c_int>() {
            return Pressure::from_level(level);
        }
        Pressure::Unknown
    }
    #[cfg(not(target_os = "macos"))]
    {
        Pressure::Unknown
    }
}

/// A process's physical footprint, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footprint {
    /// Now.
    pub now: u64,
    /// The highest since the process started.
    pub peak: u64,
}

/// Reads the physical footprint of process `pid` (same user only); `None` if it is gone
/// or cannot be read.
pub fn footprint(pid: u32) -> Option<Footprint> {
    #[cfg(target_os = "macos")]
    {
        let pid = libc::c_int::try_from(pid).ok()?;
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
        // SAFETY: `info` is a zeroed `rusage_info_v4`, valid and writable for the call;
        // the V4 flavour tells the kernel to write exactly that struct. The API takes it
        // as `*mut rusage_info_t` (a `*mut c_void`), hence the casts.
        let rc =
            unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) };
        if rc != 0 {
            return None;
        }
        // SAFETY: zeroed is a valid value for this plain-integer struct, and the call
        // succeeded, so it is fully written.
        let info = unsafe { info.assume_init() };
        Some(Footprint {
            now: info.ri_phys_footprint,
            peak: info.ri_lifetime_max_phys_footprint,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        None
    }
}

/// The memory settings in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The worker's normal peak above the model's size (`memory_target_mb`), in bytes.
    pub target: u64,
    /// Runaway protection above the model's size (`memory_limit_mb`), in bytes.
    pub limit: u64,
    /// `idle_unload_minutes = 0`: the model is kept loaded.
    pub unload_off: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            target: 600 << 20,
            limit: 1300 << 20,
            unload_off: false,
        }
    }
}

/// One look at memory.
#[derive(Debug, Clone, Copy)]
pub struct Reading {
    /// macOS's pressure.
    pub pressure: Pressure,
    /// The worker, if one runs: its process ID and footprint.
    pub worker: Option<(u32, Footprint)>,
    /// The graphics memory the worker last reported, in bytes (not in its footprint).
    pub graphics: u64,
    /// The size of the model it loads or has loaded, in bytes (0 with none): the
    /// limits are on top of it.
    pub model: u64,
    /// A model is loaded.
    pub loaded: bool,
    /// When the reading was taken.
    pub at: Instant,
}

/// After a warm that followed a critical-pressure unload, the next such unload brings no
/// warm for this long: the model then waits for a request (M4-e, never a loop).
pub const REWARM_GAP: Duration = Duration::from_secs(10 * 60);

/// What the policy asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// End this worker now (over the hard limit).
    EndWorker(u32),
    /// Unload now if idle, else after the current job.
    Unload,
    /// Load the model ahead of requests.
    Warm,
    /// Write this line to the log.
    Log(LogEvent),
}

/// The policy, with what it remembers between readings so each thing happens once.
#[derive(Debug, Default)]
pub struct Policy {
    last_pressure: Option<Pressure>,
    /// The worker already ended for the limit.
    ended: Option<u32>,
    /// The worker already noted as over the target.
    noted: Option<u32>,
    /// The worker already asked to unload for critical pressure.
    unloading: Option<u32>,
    /// Critical pressure unloaded the model while unloading was off; warm it once the
    /// unload has happened and pressure is below critical.
    owe_warm: bool,
    /// When the last such warm was asked for.
    last_warm: Option<Instant>,
}

impl Policy {
    /// Decides on one reading.
    pub fn step(&mut self, r: &Reading, limits: &Limits) -> Vec<Act> {
        let mut acts = Vec::new();
        if self.last_pressure != Some(r.pressure) {
            acts.push(Act::Log(LogEvent::PressureChanged {
                level: r.pressure.as_str(),
            }));
            self.last_pressure = Some(r.pressure);
        }
        if !limits.unload_off {
            self.owe_warm = false;
        }
        if self.owe_warm {
            let other_loaded =
                r.loaded && matches!(r.worker, Some((pid, _)) if Some(pid) != self.unloading);
            if other_loaded {
                // A request loaded the model again; nothing is owed.
                self.owe_warm = false;
            } else if !r.loaded && matches!(r.pressure, Pressure::Normal | Pressure::Warning) {
                self.owe_warm = false;
                self.last_warm = Some(r.at);
                acts.push(Act::Warm);
            }
        }
        if let Some((pid, fp)) = r.worker {
            // Its graphics memory is not in its footprint; the model's own size is
            // expected, so the limits sit on top of it.
            let used = fp.now.saturating_add(r.graphics);
            if used > r.model.saturating_add(limits.limit) {
                if self.ended != Some(pid) {
                    self.ended = Some(pid);
                    acts.push(Act::Log(LogEvent::MemoryOverLimit {
                        mb: used >> 20,
                        graphics_mb: r.graphics >> 20,
                    }));
                    acts.push(Act::EndWorker(pid));
                }
                return acts;
            }
            if used > r.model.saturating_add(limits.target) && self.noted != Some(pid) {
                self.noted = Some(pid);
                acts.push(Act::Log(LogEvent::MemoryOverTarget {
                    mb: used >> 20,
                    graphics_mb: r.graphics >> 20,
                }));
            }
            if r.pressure == Pressure::Critical && r.loaded && self.unloading != Some(pid) {
                self.unloading = Some(pid);
                self.owe_warm = limits.unload_off
                    && self
                        .last_warm
                        .is_none_or(|t| r.at.saturating_duration_since(t) >= REWARM_GAP);
                acts.push(Act::Unload);
            }
        }
        acts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    fn limits(unload_off: bool) -> Limits {
        Limits {
            target: 450 * MB,
            limit: 1536 * MB,
            unload_off,
        }
    }

    fn reading(pressure: Pressure, now_mb: Option<u64>, loaded: bool) -> Reading {
        Reading {
            pressure,
            worker: now_mb.map(|mb| {
                (
                    42,
                    Footprint {
                        now: mb * MB,
                        peak: mb * MB,
                    },
                )
            }),
            loaded,
            graphics: 0,
            model: 0,
            at: base(),
        }
    }

    #[test]
    fn graphics_memory_counts_and_the_limits_sit_on_top_of_the_model() {
        let model = 697 * MB;
        let with = |footprint_mb: u64, graphics_mb: u64| Reading {
            graphics: graphics_mb * MB,
            model,
            ..reading(Pressure::Normal, Some(footprint_mb), true)
        };
        let l = limits(false); // 450 and 1536 on top of the model
        // A normal job: 250 MB + 820 MB of graphics = 1070 MB, under 697 + 450.
        assert!(actions(&Policy::default().step(&with(250, 820), &l)).is_empty());
        let over_target = Policy::default().step(&with(250, 1000), &l);
        assert!(
            over_target.iter().any(|a| matches!(
                a,
                Act::Log(LogEvent::MemoryOverTarget {
                    mb: 1250,
                    graphics_mb: 1000
                })
            )),
            "{over_target:?}"
        );
        assert!(actions(&over_target).is_empty(), "the target only logs");
        // Graphics running away: 300 + 2000 > 697 + 1536.
        let runaway = Policy::default().step(&with(300, 2000), &l);
        assert_eq!(actions(&runaway), vec![&Act::EndWorker(42)]);
        assert!(
            runaway.contains(&Act::Log(LogEvent::MemoryOverLimit {
                mb: 2300,
                graphics_mb: 2000
            })),
            "the ending is logged with both numbers: {runaway:?}"
        );
        // The same without a model would have been over long before; with it, not yet.
        assert!(actions(&Policy::default().step(&with(300, 1900), &l)).is_empty());
    }

    fn base() -> Instant {
        static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *BASE.get_or_init(Instant::now)
    }

    fn later(mut r: Reading, minutes: u64) -> Reading {
        r.at = base() + Duration::from_secs(minutes * 60);
        r
    }

    fn with_pid(mut r: Reading, pid: u32) -> Reading {
        if let Some((p, _)) = r.worker.as_mut() {
            *p = pid;
        }
        r
    }

    fn actions(acts: &[Act]) -> Vec<&Act> {
        acts.iter().filter(|a| !matches!(a, Act::Log(_))).collect()
    }

    #[test]
    fn levels_map_to_pressure() {
        assert_eq!(Pressure::from_level(1), Pressure::Normal);
        assert_eq!(Pressure::from_level(2), Pressure::Warning);
        assert_eq!(Pressure::from_level(4), Pressure::Critical);
        assert_eq!(Pressure::from_level(0), Pressure::Unknown);
        assert_eq!(Pressure::from_level(3), Pressure::Unknown);
    }

    #[test]
    fn policy_table() {
        // (pressure, footprint MB, loaded) -> actions, on a fresh policy.
        let cases: &[(Pressure, Option<u64>, bool, &[Act])] = &[
            (Pressure::Normal, Some(200), true, &[]),
            (Pressure::Normal, Some(600), true, &[]),
            (Pressure::Warning, Some(200), true, &[]),
            (Pressure::Unknown, Some(200), true, &[]),
            (Pressure::Critical, Some(200), true, &[Act::Unload]),
            (Pressure::Critical, None, false, &[]),
            (Pressure::Normal, Some(2000), true, &[Act::EndWorker(42)]),
            (Pressure::Critical, Some(2000), true, &[Act::EndWorker(42)]),
            (Pressure::Unknown, Some(2000), true, &[Act::EndWorker(42)]),
        ];
        for (p, mb, loaded, want) in cases {
            let acts = Policy::default().step(&reading(*p, *mb, *loaded), &limits(false));
            let want: Vec<&Act> = want.iter().collect();
            assert_eq!(actions(&acts), want, "{p:?} {mb:?} {loaded}");
        }
    }

    #[test]
    fn each_thing_happens_once_per_worker() {
        let mut p = Policy::default();
        let l = limits(false);
        let over = reading(Pressure::Normal, Some(600), true);
        assert!(matches!(
            p.step(&over, &l)[..],
            [
                Act::Log(LogEvent::PressureChanged { .. }),
                Act::Log(LogEvent::MemoryOverTarget {
                    mb: 600,
                    graphics_mb: 0
                })
            ]
        ));
        assert!(p.step(&over, &l).is_empty(), "noted once");
        let crit = reading(Pressure::Critical, Some(200), true);
        assert_eq!(actions(&p.step(&crit, &l)), vec![&Act::Unload]);
        assert!(
            p.step(&crit, &l).is_empty(),
            "asked once while the job runs"
        );
        let mut next = crit;
        next.worker = Some((
            43,
            Footprint {
                now: 200 * MB,
                peak: 200 * MB,
            },
        ));
        assert_eq!(
            actions(&p.step(&next, &l)),
            vec![&Act::Unload],
            "a request served during critical pressure is unloaded right after"
        );
        let runaway = reading(Pressure::Critical, Some(2000), true);
        assert_eq!(actions(&p.step(&runaway, &l)), vec![&Act::EndWorker(42)]);
        assert!(p.step(&runaway, &l).is_empty(), "ended once");
    }

    #[test]
    fn unload_off_warms_once_after_critical_passes() {
        let mut p = Policy::default();
        let l = limits(true);
        p.step(&reading(Pressure::Warning, Some(200), true), &l);
        assert_eq!(
            actions(&p.step(&reading(Pressure::Critical, Some(200), true), &l)),
            vec![&Act::Unload],
            "unloaded even with unloading off"
        );
        assert!(actions(&p.step(&reading(Pressure::Critical, None, false), &l)).is_empty());
        assert_eq!(
            actions(&p.step(&reading(Pressure::Warning, None, false), &l)),
            vec![&Act::Warm]
        );
        assert!(
            actions(&p.step(&reading(Pressure::Critical, None, false), &l)).is_empty(),
            "nothing loaded, nothing to unload"
        );
        assert!(
            actions(&p.step(&reading(Pressure::Warning, None, false), &l)).is_empty(),
            "no reload loop: only after an unload of ours"
        );
    }

    /// A warmed model that brings critical pressure back is unloaded again but not
    /// warmed again within [`REWARM_GAP`]: never a load-unload loop.
    #[test]
    fn rewarms_at_most_once_per_gap() {
        let mut p = Policy::default();
        let l = limits(true);
        let cycle = |p: &mut Policy, pid: u32, minutes: u64| {
            let mut acts = Vec::new();
            for r in [
                with_pid(reading(Pressure::Warning, Some(200), true), pid),
                with_pid(reading(Pressure::Critical, Some(200), true), pid),
                reading(Pressure::Critical, None, false),
                reading(Pressure::Warning, None, false),
            ] {
                acts.extend(p.step(&later(r, minutes), &l));
            }
            acts.retain(|a| !matches!(a, Act::Log(_)));
            acts
        };
        assert_eq!(cycle(&mut p, 1, 0), vec![Act::Unload, Act::Warm]);
        assert_eq!(
            cycle(&mut p, 2, 1),
            vec![Act::Unload],
            "no second warm soon"
        );
        assert_eq!(cycle(&mut p, 3, 11), vec![Act::Unload, Act::Warm]);
    }

    /// The unload waited for a job and pressure eased meanwhile: the warm comes once the
    /// model is actually unloaded. Also across an unknown reading.
    #[test]
    fn warm_waits_for_the_unload_that_waited_for_a_job() {
        let mut p = Policy::default();
        let l = limits(true);
        assert_eq!(
            actions(&p.step(&reading(Pressure::Critical, Some(200), true), &l)),
            vec![&Act::Unload]
        );
        assert!(actions(&p.step(&reading(Pressure::Unknown, Some(200), true), &l)).is_empty());
        assert!(actions(&p.step(&reading(Pressure::Normal, Some(200), true), &l)).is_empty());
        assert_eq!(
            actions(&p.step(&reading(Pressure::Normal, None, false), &l)),
            vec![&Act::Warm]
        );
        assert!(actions(&p.step(&reading(Pressure::Normal, None, false), &l)).is_empty());
    }

    /// A request loaded the model before the warm was due: nothing more to do.
    #[test]
    fn a_request_that_reloads_pays_the_warm() {
        let mut p = Policy::default();
        let l = limits(true);
        p.step(&reading(Pressure::Critical, Some(200), true), &l);
        p.step(&reading(Pressure::Critical, None, false), &l);
        let reloaded = with_pid(reading(Pressure::Critical, Some(200), true), 77);
        assert_eq!(actions(&p.step(&reloaded, &l)), vec![&Act::Unload]);
        p.step(&reading(Pressure::Critical, None, false), &l);
        let again = with_pid(reading(Pressure::Warning, Some(200), true), 78);
        assert!(actions(&p.step(&again, &l)).is_empty(), "already loaded");
        assert!(actions(&p.step(&reading(Pressure::Warning, None, false), &l)).is_empty());
    }

    #[test]
    fn unload_on_never_warms() {
        let mut p = Policy::default();
        let l = limits(false);
        p.step(&reading(Pressure::Critical, Some(200), true), &l);
        assert!(actions(&p.step(&reading(Pressure::Normal, None, false), &l)).is_empty());
    }

    #[test]
    fn pressure_changes_are_logged() {
        let mut p = Policy::default();
        let l = limits(false);
        let logged = |acts: Vec<Act>| {
            acts.into_iter()
                .filter_map(|a| match a {
                    Act::Log(LogEvent::PressureChanged { level }) => Some(level),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            logged(p.step(&reading(Pressure::Warning, None, false), &l)),
            ["warning"]
        );
        assert!(logged(p.step(&reading(Pressure::Warning, None, false), &l)).is_empty());
        assert_eq!(
            logged(p.step(&reading(Pressure::Normal, None, false), &l)),
            ["normal"]
        );
    }

    #[test]
    fn own_footprint_and_pressure_can_be_read() {
        let fp = footprint(std::process::id()).expect("own footprint");
        assert!(fp.now > 0 && fp.peak >= fp.now, "{fp:?}");
        assert_ne!(pressure(), Pressure::Unknown);
        assert!(footprint(u32::MAX).is_none());
    }
}
