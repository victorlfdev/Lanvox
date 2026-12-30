//! Scheduling of media threads on Linux. A game can keep every core busy, so audio
//! must preempt it and video work must yield to it. Other platforms are left alone.

/// Runs the calling thread ahead of ordinary work. Only for threads that do a few
/// hundred microseconds of bounded work per wakeup and then sleep.
pub fn audio_thread() {
    #[cfg(target_os = "linux")]
    {
        // Below PipeWire's own data threads (which use 80 and up).
        const PRIORITY: libc::c_int = 10;
        let param = libc::sched_param {
            sched_priority: PRIORITY,
        };
        // Children must not inherit it (SCHED_RESET_ON_FORK).
        let direct = unsafe {
            libc::sched_setscheduler(0, libc::SCHED_RR | libc::SCHED_RESET_ON_FORK, &param)
        };
        if direct == 0 {
            return;
        }
        // Not allowed by the user's limits: ask RealtimeKit, off this thread because
        // it is a blocking system bus call. A raised nice level needs no CPU-time limit
        // on the whole process, which RealtimeKit demands for real-time scheduling.
        let thread = unsafe { libc::syscall(libc::SYS_gettid) } as u64;
        let _ = std::thread::Builder::new()
            .name("audio-priority".into())
            .spawn(move || {
                if let Err(error) = raise_with_rtkit(thread) {
                    eprintln!("Áudio sem prioridade elevada: {error}");
                }
            });
    }
}

#[cfg(target_os = "linux")]
fn raise_with_rtkit(thread: u64) -> zbus::Result<()> {
    const NICE: i32 = -11;
    zbus::blocking::Connection::system()?.call_method(
        Some("org.freedesktop.RealtimeKit1"),
        "/org/freedesktop/RealtimeKit1",
        Some("org.freedesktop.RealtimeKit1"),
        "MakeThreadHighPriorityWithPID",
        &(u64::from(std::process::id()), thread, NICE),
    )?;
    Ok(())
}

/// Lets the shared game win when the CPU is full. Threads spawned from this one
/// (the software encoder's workers) inherit it, so call it before creating them.
pub fn video_thread() {
    #[cfg(target_os = "linux")]
    unsafe {
        // Who = 0 is the calling thread on Linux. Never raises an app started lower.
        let current = libc::getpriority(libc::PRIO_PROCESS, 0);
        libc::setpriority(libc::PRIO_PROCESS, 0, current.max(5));
    }
}

/// Scaling and colour conversion are short jobs: waking a worker per core for each
/// picture only takes time from the game.
pub fn limit_worker_pool() {
    #[cfg(target_os = "linux")]
    {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads((cores / 3).clamp(2, 4))
            .thread_name(|index| format!("video-work-{index}"))
            .start_handler(|_| video_thread())
            .build_global();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn video_priority_applies_to_the_thread_and_its_children_only() {
        let nice = || unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        let before = nice();
        let (own, child) = std::thread::spawn(move || {
            super::video_thread();
            (nice(), std::thread::spawn(nice).join().unwrap())
        })
        .join()
        .unwrap();
        assert_eq!((own, child), (before.max(5), before.max(5)));
        assert_eq!(nice(), before);
    }
}
