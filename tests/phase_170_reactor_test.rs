//! Phase 170 — non-blocking async timer and stream readiness reactor.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use redblue::reactor::{
    Interest, Reactor, ReactorError, ReactorEvent, MAX_COMPLETED_OUTCOMES, MAX_HANDLES,
};
use redblue::scheduler::{Scheduler, SchedulerConfig};

#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;

#[test]
fn async_timer_wakes_parked_thread() {
    let reactor = Reactor::new().expect("reactor starts");
    let started = Instant::now();
    let timer = reactor
        .timer(Duration::from_millis(25))
        .expect("timer registers");
    let event = reactor
        .park(timer, Some(Duration::from_secs(5)))
        .expect("parked thread wakes when timer fires");
    match event {
        ReactorEvent::TimerFired { token } => assert_eq!(token, timer),
        other => panic!("expected timer event, got {other:?}"),
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(10),
        "timer must not fire before its deadline: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "park must wake promptly when the timer fires: {elapsed:?}"
    );
}

#[test]
fn edge_zero_millisecond_timer_and_zero_timeout_poll() {
    let reactor = Reactor::new().expect("reactor starts");
    let started = Instant::now();
    let timer = reactor.timer(Duration::ZERO).expect("0ms timer registers");
    let event = reactor
        .park(timer, Some(Duration::ZERO))
        .expect("0ms timer fires cleanly");
    assert_eq!(event, ReactorEvent::TimerFired { token: timer });
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "a 0ms timer must not hang a zero-timeout wait"
    );

    let pending = reactor
        .timer(Duration::from_secs(60))
        .expect("far timer registers");
    let poll_started = Instant::now();
    assert_eq!(
        reactor.park(pending, Some(Duration::ZERO)),
        Err(ReactorError::Timeout),
        "zero-timeout park polls once and then reports Timeout"
    );
    assert!(
        poll_started.elapsed() < Duration::from_secs(1),
        "zero-timeout park must return promptly"
    );
    assert_eq!(reactor.cancel(pending), Ok(()));
}

#[test]
fn edge_already_closed_handle_is_refused() {
    let reactor = Reactor::new().expect("reactor starts");
    assert_eq!(
        reactor.readable(-1),
        Err(ReactorError::ClosedHandle),
        "a negative descriptor is refused as closed"
    );
    #[cfg(unix)]
    assert_eq!(
        reactor.register_stream(1_000_000, Interest::ReadWrite),
        Err(ReactorError::ClosedHandle),
        "a descriptor that is not open is refused as closed"
    );
    #[cfg(not(unix))]
    assert_eq!(
        reactor.register_stream(1_000_000, Interest::ReadWrite),
        Err(ReactorError::Unsupported),
        "stream readiness is cleanly unsupported off Unix"
    );

    let timer = reactor
        .timer(Duration::from_secs(60))
        .expect("timer registers");
    assert_eq!(reactor.cancel(timer), Ok(()));
    assert_eq!(
        reactor.cancel(timer),
        Err(ReactorError::ClosedHandle),
        "cancelling an already-cancelled handle fails cleanly"
    );
    assert_eq!(
        reactor.park(timer, Some(Duration::from_secs(1))),
        Err(ReactorError::Cancelled),
        "a cancelled handle reports Cancelled to its parked waiter"
    );
    assert_eq!(
        reactor.park(timer, Some(Duration::from_secs(1))),
        Err(ReactorError::ClosedHandle),
        "a consumed cancelled handle is closed on later parks"
    );

    let fired = reactor.timer(Duration::ZERO).expect("timer registers");
    reactor
        .park(fired, Some(Duration::from_secs(1)))
        .expect("timer fires");
    assert_eq!(
        reactor.cancel(fired),
        Err(ReactorError::ClosedHandle),
        "cancelling an already-fired handle is refused"
    );
}

#[test]
fn edge_cancellation_before_readiness_wakes_waiter_promptly() {
    let reactor = Reactor::new().expect("reactor starts");
    let timer = reactor
        .timer(Duration::from_secs(60))
        .expect("long timer registers");
    let handle = reactor.handle();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        handle.cancel(timer)
    });
    let started = Instant::now();
    let result = reactor.park(timer, Some(Duration::from_secs(5)));
    let elapsed = started.elapsed();
    assert_eq!(
        canceller.join().expect("canceller joins"),
        Ok(()),
        "cancelling before the timer fires must succeed"
    );
    assert_eq!(
        result,
        Err(ReactorError::Cancelled),
        "a waiter wakes with Cancelled before the long timer deadline"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "cancellation must wake the waiter promptly, not at the timer deadline: {elapsed:?}"
    );
}

#[cfg(unix)]
#[test]
fn edge_cancellation_before_socket_readiness_wakes_waiter() {
    let reactor = Reactor::new().expect("reactor starts");
    let (server, _client) = UnixStream::pair().expect("socket pair opens");
    server
        .set_nonblocking(true)
        .expect("server socket becomes non-blocking");
    let token = reactor
        .readable(server.as_raw_fd())
        .expect("socket registers for readable readiness");
    let handle = reactor.handle();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        handle.cancel(token)
    });
    let started = Instant::now();
    let result = reactor.park(token, Some(Duration::from_secs(5)));
    let elapsed = started.elapsed();
    assert_eq!(
        canceller.join().expect("canceller joins"),
        Ok(()),
        "socket cancellation succeeds before readiness"
    );
    assert_eq!(result, Err(ReactorError::Cancelled));
    assert!(
        elapsed < Duration::from_secs(2),
        "socket cancellation must not wait for readiness: {elapsed:?}"
    );
}

#[cfg(windows)]
#[test]
fn edge_windows_stream_registration_refuses_closed_sockets_as_closed_handle() {
    let reactor = Reactor::new().expect("reactor starts");
    assert_eq!(
        reactor.register_stream(-1, Interest::ReadWrite),
        Err(ReactorError::ClosedHandle),
        "a negative socket descriptor is refused as closed"
    );
    assert_eq!(
        reactor.readable(1_000_000),
        Err(ReactorError::ClosedHandle),
        "a descriptor that is not a live Winsock socket is refused as closed"
    );
    let timer = reactor
        .timer(Duration::ZERO)
        .expect("timer registration works beside the Winsock backend");
    assert_eq!(
        reactor.park(timer, Some(Duration::from_secs(1))),
        Ok(ReactorEvent::TimerFired { token: timer }),
        "the timer side of the reactor remains functional on Windows"
    );
}

#[cfg(not(any(unix, windows)))]
#[test]
fn edge_non_unix_stream_readiness_is_cleanly_unsupported() {
    let reactor = Reactor::new().expect("reactor starts");
    assert_eq!(
        reactor.register_stream(0, Interest::ReadWrite),
        Err(ReactorError::Unsupported),
        "targets without a readiness backend report Unsupported"
    );
    assert_eq!(
        reactor.readable(0),
        Err(ReactorError::Unsupported),
        "targets without a readiness backend refuse readable registration"
    );
    let timer = reactor
        .timer(Duration::ZERO)
        .expect("timer registration still works without a readiness backend");
    assert_eq!(
        reactor.park(timer, Some(Duration::from_secs(1))),
        Ok(ReactorEvent::TimerFired { token: timer }),
        "the timer side of the reactor remains functional without a readiness backend"
    );
}

#[test]
fn edge_park_timeout_leaves_handle_live_for_retry() {
    let reactor = Reactor::new().expect("reactor starts");
    let timer = reactor
        .timer(Duration::from_millis(600))
        .expect("timer registers");
    assert_eq!(
        reactor.park(timer, Some(Duration::from_millis(15))),
        Err(ReactorError::Timeout),
        "a short timeout returns Timeout without closing the handle"
    );
    let event = reactor
        .park(timer, Some(Duration::from_secs(3)))
        .expect("retrying the same token observes the timer firing");
    assert_eq!(event, ReactorEvent::TimerFired { token: timer });
}

#[cfg(unix)]
#[test]
fn edge_stream_park_timeout_leaves_handle_live_for_readiness() {
    let reactor = Reactor::new().expect("reactor starts");
    let (mut server, mut client) = UnixStream::pair().expect("socket pair opens");
    server
        .set_nonblocking(true)
        .expect("server socket becomes non-blocking");
    let token = reactor
        .readable(server.as_raw_fd())
        .expect("socket registers for readable readiness");
    assert_eq!(
        reactor.park(token, Some(Duration::from_millis(20))),
        Err(ReactorError::Timeout),
        "a stream park timeout leaves the handle live"
    );
    client.write_all(b"z").expect("client writes payload");
    let event = reactor
        .park(token, Some(Duration::from_secs(2)))
        .expect("retrying the stream token observes readiness");
    match event {
        ReactorEvent::Ready {
            token: got,
            readiness,
        } => {
            assert_eq!(got, token);
            assert!(readiness.readable, "readable was reported after retry");
        }
        other => panic!("expected readiness event, got {other:?}"),
    }
    let mut buffer = [0u8; 1];
    server
        .read_exact(&mut buffer)
        .expect("the ready socket yields its payload");
    assert_eq!(&buffer, b"z");
}

#[test]
fn edge_unbounded_park_wakes_on_timer_deadline() {
    let reactor = Arc::new(Reactor::new().expect("reactor starts"));
    let started = Instant::now();
    let timer = reactor
        .timer(Duration::from_millis(25))
        .expect("timer registers");
    let waiter_reactor = Arc::clone(&reactor);
    let waiter = thread::spawn(move || waiter_reactor.park(timer, None));
    let event = waiter
        .join()
        .expect("waiter joins")
        .expect("unbounded park wakes when the timer fires");
    assert_eq!(event, ReactorEvent::TimerFired { token: timer });
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(10),
        "timer must not fire before its deadline: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "unbounded park wakes promptly at the timer deadline: {elapsed:?}"
    );
}

#[test]
fn edge_unbounded_wait_events_wakes_on_handle_wake() {
    let reactor = Arc::new(Reactor::new().expect("reactor starts"));
    let handle = reactor.handle();
    let waiter_reactor = Arc::clone(&reactor);
    let waiter = thread::spawn(move || waiter_reactor.wait_events(None));
    thread::sleep(Duration::from_millis(30));
    let started = Instant::now();
    handle.wake();
    let timer = reactor
        .timer(Duration::from_millis(20))
        .expect("timer registers after the wake");
    let events = waiter
        .join()
        .expect("waiter joins")
        .expect("unbounded wait_events returns cleanly");
    assert_eq!(
        events,
        vec![ReactorEvent::TimerFired { token: timer }],
        "wait_events(None) returns the timer event once a handle becomes ready"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "unbounded wait_events wakes promptly on handle.wake(): {:?}",
        started.elapsed()
    );
}

#[test]
fn edge_outcome_bound_evicts_oldest_and_keeps_recent_cancellations() {
    let reactor = Reactor::new().expect("reactor starts");
    let mut tokens = Vec::with_capacity(MAX_COMPLETED_OUTCOMES + 1);
    for _ in 0..=MAX_COMPLETED_OUTCOMES {
        let token = reactor
            .timer(Duration::from_secs(3600))
            .expect("timer registers");
        reactor.cancel(token).expect("timer cancels");
        tokens.push(token);
    }
    assert_eq!(
        reactor.park(tokens[0], Some(Duration::ZERO)),
        Err(ReactorError::ClosedHandle),
        "the oldest outcome past MAX_COMPLETED_OUTCOMES is evicted"
    );
    let last = *tokens.last().expect("at least one token was recorded");
    assert_eq!(
        reactor.park(last, Some(Duration::ZERO)),
        Err(ReactorError::Cancelled),
        "the newest cancellation outcome is still retained"
    );
}

#[test]
fn edge_timeout_fires_without_hanging_the_waiter() {
    let reactor = Reactor::new().expect("reactor starts");
    let far = reactor
        .timer(Duration::from_secs(60))
        .expect("far timer registers");
    let started = Instant::now();
    let result = reactor.park(far, Some(Duration::from_millis(25)));
    let elapsed = started.elapsed();
    assert_eq!(
        result,
        Err(ReactorError::Timeout),
        "a bounded park reports Timeout instead of hanging"
    );
    assert!(
        elapsed >= Duration::from_millis(15) && elapsed < Duration::from_secs(2),
        "the timeout must fire near its deadline: {elapsed:?}"
    );
    assert_eq!(
        reactor.cancel(far),
        Ok(()),
        "a timed-out handle remains live until cancelled"
    );

    let wait_started = Instant::now();
    let empty = Reactor::new().expect("empty reactor starts");
    let events = empty
        .wait_events(Some(Duration::from_millis(20)))
        .expect("empty reactor wait returns");
    assert!(events.is_empty(), "nothing fired during the empty wait");
    assert!(
        wait_started.elapsed() < Duration::from_secs(2),
        "wait_events honours its bounded timeout"
    );
}

#[test]
fn edge_multiple_timers_wake_in_deadline_order() {
    let reactor = Reactor::new().expect("reactor starts");
    // Register the sooner timer first so token order and deadline order agree:
    // if a loaded CI runner delays the first wait past both deadlines, the
    // returned batch is still in deadline order.
    let sooner = reactor
        .timer(Duration::from_millis(20))
        .expect("sooner timer registers");
    let later = reactor
        .timer(Duration::from_millis(600))
        .expect("later timer registers");
    let mut ordered: Vec<ReactorEvent> = reactor
        .wait_events(Some(Duration::from_secs(3)))
        .expect("first wait completes");
    assert!(
        !ordered.is_empty(),
        "at least the sooner timer must fire on the first wait"
    );
    if !ordered.contains(&ReactorEvent::TimerFired { token: later }) {
        let second = reactor
            .wait_events(Some(Duration::from_secs(3)))
            .expect("second wait completes");
        ordered.extend(second);
    }
    assert_eq!(
        ordered,
        vec![
            ReactorEvent::TimerFired { token: sooner },
            ReactorEvent::TimerFired { token: later },
        ],
        "the timers fire in deadline order even after a scheduling stall"
    );
}

#[cfg(unix)]
#[test]
fn edge_socket_readiness_wakes_parked_thread_and_supports_nonblocking_read() {
    let reactor = Reactor::new().expect("reactor starts");
    let (mut server, mut client) = UnixStream::pair().expect("socket pair opens");
    server
        .set_nonblocking(true)
        .expect("server socket becomes non-blocking");
    let token = reactor
        .readable(server.as_raw_fd())
        .expect("socket registers readable");
    let writer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(25));
        client.write_all(b"ready").expect("client writes payload");
        client
    });
    let started = Instant::now();
    let event = reactor
        .park(token, Some(Duration::from_secs(5)))
        .expect("park wakes when the socket becomes readable");
    match event {
        ReactorEvent::Ready {
            token: got,
            readiness,
        } => {
            assert_eq!(got, token);
            assert!(readiness.readable, "readable was reported");
            assert!(!readiness.writable, "writable was not requested");
        }
        other => panic!("expected readiness event, got {other:?}"),
    }
    let mut buffer = [0u8; 5];
    server
        .read_exact(&mut buffer)
        .expect("the non-blocking socket is readable after the wake");
    assert_eq!(&buffer, b"ready");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "socket readiness wake must be prompt"
    );
    let _client = writer.join().expect("writer joins");

    let writable = reactor
        .register_stream(server.as_raw_fd(), Interest::ReadWrite)
        .expect("consumed descriptor registers for write readiness");
    let write_event = reactor
        .park(writable, Some(Duration::from_secs(2)))
        .expect("connected socket becomes writable");
    match write_event {
        ReactorEvent::Ready { readiness, .. } => {
            assert!(readiness.writable, "writable readiness flag is set");
        }
        other => panic!("expected writable readiness event, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn edge_duplicate_stream_registration_is_refused_and_reusable_after_fire() {
    let reactor = Reactor::new().expect("reactor starts");
    let (server, _client) = UnixStream::pair().expect("socket pair opens");
    server
        .set_nonblocking(true)
        .expect("server socket becomes non-blocking");
    let token = reactor
        .register_stream(server.as_raw_fd(), Interest::ReadWrite)
        .expect("first stream registration succeeds");
    assert_eq!(
        reactor.readable(server.as_raw_fd()),
        Err(ReactorError::AlreadyRegistered),
        "registering the same descriptor twice is refused"
    );
    assert_eq!(reactor.cancel(token), Ok(()));
    let second = reactor
        .readable(server.as_raw_fd())
        .expect("a cancelled descriptor can be registered again");
    assert_ne!(token, second, "reactor tokens are never reused");
    assert_eq!(reactor.cancel(second), Ok(()));
}

#[test]
fn edge_handles_and_wakeup_surface_are_bounded() {
    let reactor = Reactor::new().expect("reactor starts");
    let mut tokens = Vec::new();
    for _ in 0..MAX_HANDLES {
        tokens.push(
            reactor
                .timer(Duration::from_secs(3600))
                .expect("timer within the handle bound registers"),
        );
    }
    assert_eq!(
        reactor.timer(Duration::from_secs(3600)),
        Err(ReactorError::TooManyHandles { max: MAX_HANDLES }),
        "one handle past the live bound is refused cleanly"
    );
    assert_eq!(reactor.cancel(tokens[0]), Ok(()));
    let replacement = reactor
        .timer(Duration::from_secs(3600))
        .expect("cancelling a handle frees one slot");
    assert!(replacement.get() > tokens[MAX_HANDLES - 1].get());
    for token in &tokens[1..] {
        reactor.cancel(*token).expect("remaining handles cancel");
    }
    reactor.cancel(replacement).expect("replacement cancels");
}

#[test]
fn edge_scheduler_worker_task_parks_on_reactor_and_wakes_on_timer_or_cancel() {
    let reactor = Arc::new(Reactor::new().expect("reactor starts"));
    let scheduler = Scheduler::new(SchedulerConfig::new(2, 8)).expect("scheduler starts");

    let timer = reactor
        .timer(Duration::from_millis(20))
        .expect("timer registers");
    let task_reactor = Arc::clone(&reactor);
    let results = scheduler.run_batch(vec![move || {
        task_reactor.park(timer, Some(Duration::from_secs(2)))
    }]);
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0]
            .as_ref()
            .expect("scheduler worker returns its reactor result"),
        &Ok(ReactorEvent::TimerFired { token: timer })
    );

    let cancelled = reactor
        .timer(Duration::from_secs(60))
        .expect("long timer registers");
    let handle = reactor.handle();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(25));
        handle.cancel(cancelled)
    });
    let task_reactor = Arc::clone(&reactor);
    let results = scheduler.run_batch(vec![move || {
        task_reactor.park(cancelled, Some(Duration::from_secs(5)))
    }]);
    assert_eq!(canceller.join().expect("canceller joins"), Ok(()));
    assert_eq!(
        results[0]
            .as_ref()
            .expect("scheduler worker observes cancellation"),
        &Err(ReactorError::Cancelled)
    );

    scheduler.shutdown().expect("scheduler shuts down cleanly");
}

#[test]
fn edge_wait_events_reports_unparked_cancellation() {
    let reactor = Reactor::new().expect("reactor starts");
    let token = reactor
        .timer(Duration::from_secs(60))
        .expect("timer registers");
    assert_eq!(reactor.cancel(token), Ok(()));
    let events = reactor
        .wait_events(Some(Duration::ZERO))
        .expect("wait_events returns the cancellation");
    assert_eq!(
        events,
        vec![ReactorEvent::Cancelled { token }],
        "an unparked cancellation is visible to a scheduler-driven wait_events loop"
    );
    assert_eq!(
        reactor.park(token, Some(Duration::ZERO)),
        Err(ReactorError::ClosedHandle),
        "wait_events consumed the one-shot cancellation outcome"
    );
}

#[test]
fn edge_manual_completion_handle_signals_and_cancels_cleanly() {
    let reactor = Arc::new(Reactor::new().expect("reactor starts"));
    let token = reactor.manual().expect("manual handle registers");
    assert_eq!(
        reactor.signal(token),
        Ok(()),
        "a manual handle is completed by signal"
    );
    assert_eq!(
        reactor.park(token, Some(Duration::ZERO)),
        Ok(ReactorEvent::Signaled { token }),
        "the parked waiter observes the manual completion"
    );
    assert_eq!(
        reactor.signal(token),
        Err(ReactorError::ClosedHandle),
        "signalling an already completed manual handle is refused"
    );

    let timer = reactor
        .timer(Duration::from_secs(60))
        .expect("timer registers");
    assert_eq!(
        reactor.signal(timer),
        Err(ReactorError::NotSignalable),
        "only a manual handle can be signalled"
    );
    assert_eq!(reactor.cancel(timer), Ok(()));

    let waiter_token = reactor.manual().expect("second manual handle registers");
    let waiter_reactor = Arc::clone(&reactor);
    let waiter = thread::spawn(move || waiter_reactor.park(waiter_token, None));
    thread::sleep(Duration::from_millis(30));
    assert_eq!(
        reactor.cancel(waiter_token),
        Ok(()),
        "a manual handle can be cancelled while a waiter is parked"
    );
    assert_eq!(
        waiter.join().expect("manual waiter joins"),
        Err(ReactorError::Cancelled),
        "the parked manual waiter wakes with Cancelled"
    );
}

#[test]
fn edge_scheduler_run_io_batch_completes_through_reactor() {
    let scheduler = Scheduler::new(SchedulerConfig::new(2, 8)).expect("scheduler starts");
    let results = scheduler.run_io_batch(vec![|| 2 + 3, || {
        thread::sleep(Duration::from_millis(10));
        7
    }]);
    assert_eq!(
        results,
        vec![Ok(5), Ok(7)],
        "run_io_batch returns worker results in input order through the reactor wait"
    );
    scheduler.shutdown().expect("scheduler shuts down cleanly");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn edge_stdlib_files_read_uses_reactor_backed_scheduler_path() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock is after the epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "redblue_phase170_files_{}_{}",
        std::process::id(),
        stamp
    ));
    std::fs::create_dir_all(&dir).expect("temp dir creates");
    let path = dir.join("reactor.txt");
    std::fs::write(&path, "reactor wired").expect("fixture file writes");
    let literal = {
        let raw = path.to_string_lossy();
        let mut out = String::from("\"");
        for c in raw.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                other => out.push(other),
            }
        }
        out.push('"');
        out
    };
    let missing = format!("{literal}.missing");
    assert!(
        redblue::run_source_value(&format!("files.read({missing})")).is_err(),
        "a missing path still fails cleanly through the reactor-backed path"
    );
    let value = redblue::run_source_value(&format!("files.read({literal})"))
        .expect("files.read runs through the scheduler/reactor path");
    assert_eq!(value, redblue::Value::Text("reactor wired".to_string()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn edge_stdlib_network_get_runs_through_reactor_backed_scheduler_path() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener binds");
    let address = listener.local_addr().expect("listener address");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("client connects");
        let mut request = [0u8; 512];
        let _ = stream.read(&mut request);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello")
            .expect("response writes");
    });
    let value = redblue::run_source_value(&format!("network.get(\"http://{address}/\")"))
        .expect("network.get runs through the scheduler/reactor path");
    assert_eq!(value, redblue::Value::Text("hello".to_string()));
    server.join().expect("server thread joins");
}

#[test]
fn edge_cancellation_wakes_intended_waiter_among_multiple_parked_threads() {
    let reactor = Arc::new(Reactor::new().expect("reactor starts"));
    let first = reactor
        .timer(Duration::from_secs(60))
        .expect("first timer registers");
    let second = reactor
        .timer(Duration::from_secs(60))
        .expect("second timer registers");

    let first_reactor = Arc::clone(&reactor);
    let first_waiter =
        thread::spawn(move || first_reactor.park(first, Some(Duration::from_secs(5))));
    let second_reactor = Arc::clone(&reactor);
    let second_waiter =
        thread::spawn(move || second_reactor.park(second, Some(Duration::from_secs(5))));
    thread::sleep(Duration::from_millis(50));

    let handle = reactor.handle();
    let cancel_started = Instant::now();
    assert_eq!(handle.cancel(first), Ok(()));
    assert_eq!(
        first_waiter.join().expect("first waiter joins"),
        Err(ReactorError::Cancelled),
        "the intended waiter observes its cancellation"
    );
    assert!(
        cancel_started.elapsed() < Duration::from_secs(2),
        "cancellation must wake the intended waiter promptly: {:?}",
        cancel_started.elapsed()
    );

    let second_cancel_started = Instant::now();
    assert_eq!(handle.cancel(second), Ok(()));
    assert_eq!(
        second_waiter.join().expect("second waiter joins"),
        Err(ReactorError::Cancelled),
        "the other waiter still receives its own cancellation"
    );
    assert!(
        second_cancel_started.elapsed() < Duration::from_secs(2),
        "the second waiter must also wake promptly: {:?}",
        second_cancel_started.elapsed()
    );
}

#[test]
fn edge_timer_overflow_is_refused() {
    let reactor = Reactor::new().expect("reactor starts");
    assert_eq!(
        reactor.timer(Duration::MAX),
        Err(ReactorError::TimerOverflow),
        "a timer delay that overflows the monotonic clock is refused cleanly"
    );
    assert_eq!(
        reactor.register_timer(Duration::MAX),
        Err(ReactorError::TimerOverflow),
        "the register_timer alias reports the same TimerOverflow error"
    );
}

#[cfg(not(unix))]
#[test]
fn edge_max_duration_wait_events_clamps_deadline_and_wakes_on_timer() {
    let reactor = Arc::new(Reactor::new().expect("reactor starts"));
    let waiter_reactor = Arc::clone(&reactor);
    let started = Instant::now();
    let waiter = thread::spawn(move || waiter_reactor.wait_events(Some(Duration::MAX)));
    thread::sleep(Duration::from_millis(30));
    let timer = reactor
        .timer(Duration::from_millis(20))
        .expect("timer registers while the max-duration wait is blocked");
    let events = waiter
        .join()
        .expect("waiter joins")
        .expect("max-duration wait returns cleanly");
    assert_eq!(
        events,
        vec![ReactorEvent::TimerFired { token: timer }],
        "an overflowing bounded wait still observes a timer instead of hanging"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the clamped backend deadline must not delay the timer wakeup"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn edge_network_worker_error_maps_pool_busy_and_timeout_to_runtime_with_span() {
    use redblue::scheduler::TaskError;
    use redblue::{Error, Span};

    let span = Span::new(4, 7);
    let check = |call: &str, error: TaskError, expected: &str| {
        let mapped = redblue::network_worker_error_for_test(call, error, span);
        match mapped {
            Error::Runtime(message, actual_span) => {
                assert_eq!(message, expected, "unexpected runtime error wording");
                assert_eq!(actual_span, span, "the source span must be preserved");
            }
            other => panic!("expected Error::Runtime, got {other:?}"),
        }
    };

    check(
        "get",
        TaskError::PoolBusy,
        "network.get could not start: all blocking I/O worker slots are busy",
    );
    check(
        "post",
        TaskError::PoolBusy,
        "network.post could not start: all blocking I/O worker slots are busy",
    );
    check(
        "get",
        TaskError::Timeout,
        "network.get timed out waiting for the blocking I/O worker: task timed out waiting for completion",
    );
    check(
        "post",
        TaskError::Timeout,
        "network.post timed out waiting for the blocking I/O worker: task timed out waiting for completion",
    );
    check(
        "get",
        TaskError::Cancelled,
        "HTTP request failed: task was cancelled",
    );
    check(
        "post",
        TaskError::Panicked("boom".to_string()),
        "HTTP request failed: task panicked: boom",
    );

    let busy = redblue::network_worker_error_for_test("get", TaskError::PoolBusy, span);
    assert!(
        !busy.message().contains("HTTP request failed"),
        "a saturated worker pool must not be reported as an HTTP request failure"
    );
}
