//! Real-time priority for the host's audio thread.
//!
//! Linux: `SCHED_FIFO` directly, or through rtkit (the service PipeWire uses), under a CPU-time
//! limit. macOS: a Mach time-constraint policy, which Core Audio's own threads use too.

#![allow(unsafe_code)]

/// Best effort real-time priority for the calling thread; whether it was granted.
pub fn try_realtime() -> bool {
    imp::try_realtime()
}

#[cfg(target_os = "linux")]
mod imp {
    /// Real-time priority asked for (rtkit's usual maximum is 20).
    const RT_PRIORITY: i32 = 20;
    /// CPU time a real-time thread may use without sleeping before the kernel stops it; rtkit
    /// requires a limit no higher than its own (200 ms by default).
    const RT_TIME_US: u64 = 200_000;

    fn is_realtime() -> bool {
        // SAFETY: querying our own thread's policy.
        let policy = unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK;
        policy == libc::SCHED_FIFO || policy == libc::SCHED_RR
    }

    /// Asks rtkit (the system service PipeWire uses) to make this thread real-time.
    fn rtkit(tid: i64) -> bool {
        let pid = std::process::id().to_string();
        let tid = tid.to_string();
        let prio = RT_PRIORITY.to_string();
        let quiet = |c: &mut std::process::Command| {
            c.stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        quiet(std::process::Command::new("busctl").args([
            "--system",
            "call",
            "org.freedesktop.RealtimeKit1",
            "/org/freedesktop/RealtimeKit1",
            "org.freedesktop.RealtimeKit1",
            "MakeThreadRealtimeWithPID",
            "ttu",
            &pid,
            &tid,
            &prio,
        ])) || quiet(std::process::Command::new("dbus-send").args([
            "--system",
            "--print-reply",
            "--dest=org.freedesktop.RealtimeKit1",
            "/org/freedesktop/RealtimeKit1",
            "org.freedesktop.RealtimeKit1.MakeThreadRealtimeWithPID",
            &format!("uint64:{pid}"),
            &format!("uint64:{tid}"),
            &format!("uint32:{prio}"),
        ]))
    }

    /// Best effort real-time priority for the calling thread: directly (needs an rtprio limit)
    /// or through rtkit. Sets a CPU-time limit first, so a runaway plugin gets stopped by the
    /// kernel instead of freezing the desktop.
    pub fn try_realtime() -> bool {
        // SAFETY: plain syscalls on our own process/thread.
        unsafe {
            let lim = libc::rlimit {
                rlim_cur: RT_TIME_US,
                rlim_max: RT_TIME_US,
            };
            libc::setrlimit(libc::RLIMIT_RTTIME, &lim);
            let p = libc::sched_param {
                sched_priority: RT_PRIORITY,
            };
            if libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &p) == 0 {
                return true;
            }
        }
        // SAFETY: gettid has no preconditions.
        let tid = unsafe { libc::gettid() } as i64;
        rtkit(tid) && is_realtime()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use mach2::mach_init::mach_thread_self;
    use mach2::mach_time::{mach_timebase_info, mach_timebase_info_data_t};
    use mach2::thread_policy::{
        THREAD_TIME_CONSTRAINT_POLICY, THREAD_TIME_CONSTRAINT_POLICY_COUNT, thread_policy_set,
        thread_time_constraint_policy_data_t,
    };

    /// The audio block the thread is promised each period: a 256-frame block at 48 kHz.
    const PERIOD_NS: u64 = 5_333_333;

    pub fn try_realtime() -> bool {
        // SAFETY: querying the timebase and setting our own thread's policy with a fully
        // initialised policy struct of the documented size.
        unsafe {
            let mut tb = mach_timebase_info_data_t { numer: 0, denom: 0 };
            if mach_timebase_info(&mut tb) != 0 || tb.numer == 0 {
                return false;
            }
            let ticks = |ns: u64| (ns * u64::from(tb.denom) / u64::from(tb.numer)) as u32;
            let mut policy = thread_time_constraint_policy_data_t {
                period: ticks(PERIOD_NS),
                computation: ticks(PERIOD_NS / 2),
                constraint: ticks(PERIOD_NS),
                preemptible: 1,
            };
            thread_policy_set(
                mach_thread_self(),
                THREAD_TIME_CONSTRAINT_POLICY,
                (&mut policy as *mut thread_time_constraint_policy_data_t).cast(),
                THREAD_TIME_CONSTRAINT_POLICY_COUNT,
            ) == 0
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod imp {
    pub fn try_realtime() -> bool {
        false
    }
}
