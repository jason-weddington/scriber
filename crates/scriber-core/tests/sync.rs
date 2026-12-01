//! The value that loads once: the speech model, shared by the warm-up and
//! every transcription.

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use scriber_core::ports::PortError;
    use scriber_core::sync::{Closed, LoadOnce, NotLoaded, lock};

    type Got = Result<u32, PortError>;

    #[test]
    fn it_loads_on_first_use_and_keeps_the_value() {
        let once = LoadOnce::<u32>::default();
        let loads = AtomicU32::new(0);
        let mut load = || -> Got {
            let _n = loads.fetch_add(1, Ordering::SeqCst);
            Ok(7)
        };
        let mut read = |v: &mut u32| -> Got { Ok(*v) };
        assert_eq!(once.with(&mut load, &mut read), Ok(7), "loaded");
        let mut bump = |v: &mut u32| -> Got {
            *v += 1;
            Ok(*v)
        };
        assert_eq!(
            once.with(&mut load, &mut bump),
            Ok(8),
            "kept, and work can change it"
        );
        assert_eq!(once.with(&mut load, &mut read), Ok(8), "the change is kept");
        assert_eq!(loads.load(Ordering::SeqCst), 1, "loaded once");
    }

    #[test]
    fn a_failed_load_is_tried_again_and_a_failed_work_keeps_the_value() {
        let once = LoadOnce::<u32>::default();
        let mut read = |v: &mut u32| -> Got { Ok(*v) };
        let mut corrupt = || -> Got { Err(PortError("corrupt".to_string())) };
        let mut three = || -> Got { Ok(3) };
        let mut nine = || -> Got { Ok(9) };
        let mut refuse = |_: &mut u32| -> Got { Err(PortError("bad input".to_string())) };
        assert_eq!(
            once.with(&mut corrupt, &mut read),
            Err(PortError("corrupt".to_string())),
            "the load's error"
        );
        assert_eq!(once.with(&mut three, &mut read), Ok(3), "tried again");
        assert_eq!(
            once.with(&mut nine, &mut refuse),
            Err(PortError("bad input".to_string())),
            "the work's error"
        );
        assert_eq!(once.with(&mut nine, &mut read), Ok(3), "still loaded");
    }

    #[test]
    fn a_caller_that_arrives_during_a_load_waits_for_it_and_does_not_load_again() {
        let once = Arc::new(LoadOnce::<u32>::default());
        let loads = Arc::new(AtomicU32::new(0));
        let (started, wait_started) = mpsc::channel();
        let (go, wait_go) = mpsc::channel::<()>();
        let warm = {
            let (once, loads) = (Arc::clone(&once), Arc::clone(&loads));
            thread::spawn(move || -> Got {
                let mut load = || -> Got {
                    let _n = loads.fetch_add(1, Ordering::SeqCst);
                    started.send(()).unwrap();
                    wait_go.recv().unwrap();
                    Ok(5)
                };
                once.with(&mut load, &mut |v: &mut u32| -> Got { Ok(*v) })
            })
        };
        wait_started.recv().unwrap();
        let (finished, wait_finished) = mpsc::channel();
        let transcribe = {
            let (once, loads) = (Arc::clone(&once), Arc::clone(&loads));
            thread::spawn(move || {
                let mut load = || -> Got {
                    let _n = loads.fetch_add(1, Ordering::SeqCst);
                    Ok(6)
                };
                let got = once.with(&mut load, &mut |v: &mut u32| -> Got { Ok(*v) });
                finished.send(got).unwrap();
            })
        };
        assert!(
            wait_finished
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "the second caller waits while the first loads"
        );
        go.send(()).unwrap();
        assert_eq!(warm.join().unwrap(), Ok(5), "the warm-up loaded");
        assert_eq!(
            wait_finished.recv().unwrap(),
            Ok(5),
            "the first load's value"
        );
        transcribe.join().unwrap();
        assert_eq!(loads.load(Ordering::SeqCst), 1, "loaded once");
    }

    #[test]
    fn lock_carries_on_past_a_panic() {
        let shared = Arc::new(Mutex::new(1));
        let clone = Arc::clone(&shared);
        let panicked = thread::spawn(move || {
            let _held = clone.lock().unwrap();
            panic!("poisoned on purpose");
        })
        .join();
        assert!(panicked.is_err(), "the thread panicked holding the lock");
        assert_eq!(*lock(&shared), 1, "the value is still there");
    }

    fn shut() -> PortError {
        PortError("the engine has shut down".to_string())
    }

    #[test]
    fn closed_is_a_port_error_naming_the_shutdown() {
        assert_eq!(PortError::from(Closed), shut(), "the sentence");
    }

    #[test]
    fn close_frees_the_value_once() {
        let empty = LoadOnce::<Arc<()>>::default();
        assert!(!empty.close(), "nothing loaded, nothing freed");
        let once = LoadOnce::<Arc<()>>::default();
        let value = Arc::new(());
        let mut load = || -> Result<Arc<()>, PortError> { Ok(Arc::clone(&value)) };
        once.with(&mut load, &mut |_: &mut Arc<()>| -> Result<(), PortError> {
            Ok(())
        })
        .unwrap();
        assert_eq!(Arc::strong_count(&value), 2, "loaded and kept");
        assert!(once.close(), "the loaded value is freed");
        assert_eq!(Arc::strong_count(&value), 1, "dropped before close returns");
        assert!(!once.close(), "already closed");
    }

    #[test]
    fn nothing_loads_after_close() {
        let once = LoadOnce::<u32>::default();
        let (loads, works) = (AtomicU32::new(0), AtomicU32::new(0));
        assert!(!once.close(), "nothing loaded");
        let got = once.with(
            &mut || -> Got {
                let _n = loads.fetch_add(1, Ordering::SeqCst);
                Ok(1)
            },
            &mut |v: &mut u32| -> Got {
                let _n = works.fetch_add(1, Ordering::SeqCst);
                Ok(*v)
            },
        );
        assert_eq!(got, Err(shut()), "refused");
        assert_eq!(loads.load(Ordering::SeqCst), 0, "no load");
        assert_eq!(works.load(Ordering::SeqCst), 0, "no work");
    }

    /// A thread inside `work` on `once`, until a message arrives on the
    /// returned sender; returns once it is inside.
    fn held(once: &Arc<LoadOnce<u32>>) -> (mpsc::Sender<()>, thread::JoinHandle<Got>) {
        let (inside, wait_inside) = mpsc::channel();
        let (release, wait_release) = mpsc::channel::<()>();
        let once = Arc::clone(once);
        let a = thread::spawn(move || {
            once.with(&mut || -> Got { Ok(4) }, &mut |v: &mut u32| -> Got {
                inside.send(()).unwrap();
                wait_release.recv().unwrap();
                Ok(*v)
            })
        });
        wait_inside.recv().unwrap();
        (release, a)
    }

    fn closing(once: &Arc<LoadOnce<u32>>) -> mpsc::Receiver<bool> {
        let (closed, wait_closed) = mpsc::channel();
        let once = Arc::clone(once);
        let _c = thread::spawn(move || closed.send(once.close()).unwrap());
        wait_closed
    }

    #[test]
    fn close_waits_for_work_in_progress() {
        let once = Arc::new(LoadOnce::<u32>::default());
        let (release, a) = held(&once);
        let wait_closed = closing(&once);
        assert!(
            wait_closed
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "close waits for the work"
        );
        release.send(()).unwrap();
        assert_eq!(a.join().unwrap(), Ok(4), "the work finished");
        assert_eq!(
            wait_closed.recv_timeout(Duration::from_secs(5)),
            Ok(true),
            "then the value was freed"
        );
    }

    #[test]
    fn callers_waiting_for_the_value_are_refused_once_closing() {
        // Case 1: a caller queued on the mutex behind in-flight work is refused
        // without running either its loader or its work.
        let once = Arc::new(LoadOnce::<u32>::default());
        let (release, a) = held(&once);
        let counts = Arc::new((AtomicU32::new(0), AtomicU32::new(0)));
        let b = {
            let (once, counts) = (Arc::clone(&once), Arc::clone(&counts));
            thread::spawn(move || {
                once.with(
                    &mut || -> Got {
                        let _n = counts.0.fetch_add(1, Ordering::SeqCst);
                        Ok(5)
                    },
                    &mut |v: &mut u32| -> Got {
                        let _n = counts.1.fetch_add(1, Ordering::SeqCst);
                        Ok(*v)
                    },
                )
            })
        };
        let wait_closed = closing(&once);
        thread::sleep(Duration::from_millis(100));
        release.send(()).unwrap();
        assert_eq!(a.join().unwrap(), Ok(4), "the work finished");
        assert_eq!(b.join().unwrap(), Err(shut()), "the waiter is refused");
        assert_eq!(counts.0.load(Ordering::SeqCst), 0, "no load");
        assert_eq!(counts.1.load(Ordering::SeqCst), 0, "no work");
        assert_eq!(
            wait_closed.recv_timeout(Duration::from_secs(5)),
            Ok(true),
            "the value was freed"
        );

        // Case 2: a caller queued behind a gated loader that fails (leaving the
        // cell empty) is still refused once close marks the cell closed, and
        // its own loader probe stays untouched.
        let empty = Arc::new(LoadOnce::<u32>::default());
        let (in_load_tx, in_load_rx) = mpsc::channel();
        let (go_load_tx, go_load_rx) = mpsc::channel::<()>();
        let failing_loader = {
            let empty = Arc::clone(&empty);
            thread::spawn(move || {
                empty.with(
                    &mut || -> Got {
                        in_load_tx.send(()).unwrap();
                        go_load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                        Err(PortError("backend init failed".to_string()))
                    },
                    &mut |v: &mut u32| -> Got { Ok(*v) },
                )
            })
        };
        in_load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let probe_loads = Arc::new(AtomicU32::new(0));
        let probe_works = Arc::new(AtomicU32::new(0));
        let queued = {
            let (empty, probe_loads, probe_works) = (
                Arc::clone(&empty),
                Arc::clone(&probe_loads),
                Arc::clone(&probe_works),
            );
            thread::spawn(move || {
                empty.with(
                    &mut || -> Got {
                        let _n = probe_loads.fetch_add(1, Ordering::SeqCst);
                        Ok(9)
                    },
                    &mut |v: &mut u32| -> Got {
                        let _n = probe_works.fetch_add(1, Ordering::SeqCst);
                        Ok(*v)
                    },
                )
            })
        };
        thread::sleep(Duration::from_millis(50));
        let wait_empty_closed = closing(&empty);
        thread::sleep(Duration::from_millis(50));
        go_load_tx.send(()).unwrap();
        assert_eq!(
            failing_loader.join().unwrap(),
            Err(PortError("backend init failed".to_string())),
            "in-flight failing loader finishes with its error"
        );
        assert_eq!(
            queued.join().unwrap(),
            Err(shut()),
            "queued waiter sees Closed even though cell stayed empty"
        );
        assert_eq!(
            probe_loads.load(Ordering::SeqCst),
            0,
            "loader probe stays untouched once close marks the cell closed"
        );
        assert_eq!(
            probe_works.load(Ordering::SeqCst),
            0,
            "work probe stays untouched once close marks the cell closed"
        );
        assert_eq!(
            wait_empty_closed.recv_timeout(Duration::from_secs(5)),
            Ok(false),
            "nothing was installed to free"
        );
    }

    #[test]
    fn not_loaded_is_a_port_error_and_with_loaded_distinguishes_empty_from_closed() {
        let not_loaded = PortError::from(NotLoaded);
        assert_eq!(
            not_loaded,
            PortError("the speech model is not loaded".to_string()),
            "NotLoaded sentence"
        );

        let once = LoadOnce::<u32>::default();
        let works = AtomicU32::new(0);
        assert_eq!(
            once.with_loaded(&mut |v: &mut u32| -> Got {
                let _n = works.fetch_add(1, Ordering::SeqCst);
                Ok(*v)
            }),
            Err(not_loaded.clone()),
            "open empty cell returns NotLoaded without running work"
        );
        assert_eq!(works.load(Ordering::SeqCst), 0, "work did not run");

        // Load once, then with_loaded uses and mutates the resident value.
        assert_eq!(
            once.with(&mut || -> Got { Ok(10) }, &mut |v: &mut u32| -> Got {
                Ok(*v)
            }),
            Ok(10),
            "loaded"
        );
        assert_eq!(
            once.with_loaded(&mut |v: &mut u32| -> Got {
                *v += 5;
                Ok(*v)
            }),
            Ok(15),
            "with_loaded runs on resident value"
        );
        assert_eq!(
            once.with_loaded(&mut |_: &mut u32| -> Got { Err(PortError("decode failed".into())) }),
            Err(PortError("decode failed".into())),
            "work error propagates"
        );
        assert!(once.is_loaded(), "work error leaves value resident");

        // Releasing returns to open empty -> NotLoaded again.
        assert!(once.release(), "release frees loaded value");
        assert_eq!(
            once.with_loaded(&mut |v: &mut u32| -> Got { Ok(*v) }),
            Err(not_loaded),
            "released cell returns NotLoaded"
        );

        // Closing an empty cell returns Closed (not NotLoaded).
        assert!(!once.close(), "closing an empty cell frees nothing");
        assert_eq!(
            once.with_loaded(&mut |v: &mut u32| -> Got { Ok(*v) }),
            Err(shut()),
            "closed empty cell reports Closed rather than NotLoaded"
        );
    }

    #[test]
    fn is_loaded_reports_residency_without_blocking_on_value_mutex() {
        let once = Arc::new(LoadOnce::<u32>::default());
        assert!(!once.is_loaded(), "starts unloaded");

        // While initial loader holds the mutex, is_loaded() answers false without blocking.
        let (in_load_tx, in_load_rx) = mpsc::channel();
        let (go_load_tx, go_load_rx) = mpsc::channel::<()>();
        let loader = {
            let once = Arc::clone(&once);
            thread::spawn(move || {
                once.with(
                    &mut || -> Got {
                        in_load_tx.send(()).unwrap();
                        go_load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                        Ok(42)
                    },
                    &mut |v: &mut u32| -> Got { Ok(*v) },
                )
            })
        };
        in_load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            !once.is_loaded(),
            "is_loaded answers false while initial load holds the mutex"
        );
        go_load_tx.send(()).unwrap();
        assert_eq!(loader.join().unwrap(), Ok(42), "initial load finished");
        assert!(once.is_loaded(), "is_loaded is true once installed");

        // While work holds the mutex, is_loaded() answers true without blocking.
        let (release, worker) = held(&once);
        assert!(
            once.is_loaded(),
            "is_loaded answers true while another thread holds the value mutex"
        );
        release.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), Ok(42), "work finished");
    }

    #[test]
    fn release_is_reversible_and_duplicate_release_returns_false() {
        let once = LoadOnce::<Arc<()>>::default();
        assert!(!once.release(), "release on empty cell returns false");
        assert!(!once.is_loaded(), "still unloaded");

        let loads = AtomicU32::new(0);
        let first = Arc::new(());
        let first_clone = Arc::clone(&first);
        once.with(
            &mut || -> Result<Arc<()>, PortError> {
                let _n = loads.fetch_add(1, Ordering::SeqCst);
                Ok(Arc::clone(&first_clone))
            },
            &mut |_| Ok(()),
        )
        .unwrap();
        drop(first_clone);
        assert!(once.is_loaded(), "loaded first time");
        assert_eq!(Arc::strong_count(&first), 2, "first value held");

        assert!(once.release(), "first release frees value");
        assert!(!once.is_loaded(), "unloaded after release");
        assert_eq!(
            Arc::strong_count(&first),
            1,
            "first value dropped before release returned"
        );
        assert!(!once.release(), "duplicate release returns false");

        let second = Arc::new(());
        let second_clone = Arc::clone(&second);
        once.with(
            &mut || -> Result<Arc<()>, PortError> {
                let _n = loads.fetch_add(1, Ordering::SeqCst);
                Ok(Arc::clone(&second_clone))
            },
            &mut |_| Ok(()),
        )
        .unwrap();
        drop(second_clone);
        assert_eq!(loads.load(Ordering::SeqCst), 2, "reloaded after release");
        assert!(once.is_loaded(), "loaded second time");
        assert_eq!(Arc::strong_count(&second), 2, "second value held");

        assert!(once.close(), "close frees reloaded value");
        assert!(!once.is_loaded(), "unloaded after close");
        assert_eq!(
            Arc::strong_count(&second),
            1,
            "second value dropped before close returned"
        );
        assert!(!once.release(), "release after close returns false");
    }

    struct GatedDrop {
        entered: mpsc::Sender<()>,
        gate: mpsc::Receiver<()>,
        dropped: Arc<AtomicBool>,
    }

    impl Drop for GatedDrop {
        fn drop(&mut self) {
            let _sent = self.entered.send(());
            let _opened = self.gate.recv_timeout(Duration::from_secs(5));
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    fn load_gated(
        once: &LoadOnce<GatedDrop>,
    ) -> (mpsc::Receiver<()>, mpsc::Sender<()>, Arc<AtomicBool>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let dropped = Arc::new(AtomicBool::new(false));
        let mut val = Some(GatedDrop {
            entered: entered_tx,
            gate: gate_rx,
            dropped: Arc::clone(&dropped),
        });
        once.with(
            &mut || -> Result<GatedDrop, PortError> { Ok(val.take().unwrap()) },
            &mut |_| Ok(()),
        )
        .unwrap();
        (entered_rx, gate_tx, dropped)
    }

    #[test]
    fn concurrent_close_calls_wait_for_destruction_to_complete() {
        let once = Arc::new(LoadOnce::<GatedDrop>::default());
        let (drop_entered, drop_gate, dropped) = load_gated(&once);

        let (c1_tx, c1_rx) = mpsc::channel();
        let t1 = {
            let once = Arc::clone(&once);
            thread::spawn(move || c1_tx.send(once.close()).unwrap())
        };
        drop_entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            !once.is_loaded(),
            "residency clears under mutex before destruction finishes"
        );

        let (c2_tx, c2_rx) = mpsc::channel();
        let t2 = {
            let once = Arc::clone(&once);
            thread::spawn(move || c2_tx.send(once.close()).unwrap())
        };
        assert!(
            c1_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "first close waits for destruction"
        );
        assert!(
            c2_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "concurrent second close also waits for destruction"
        );
        assert!(!dropped.load(Ordering::SeqCst), "not yet destroyed");

        drop_gate.send(()).unwrap();
        let r1 = c1_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let r2 = c2_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            dropped.load(Ordering::SeqCst),
            "destruction completed before both close calls returned"
        );
        assert_eq!((r1, r2), (true, false), "first freed, second saw empty");
        t1.join().unwrap();
        t2.join().unwrap();
    }

    #[test]
    fn close_racing_release_waits_for_release_destruction_to_complete() {
        let once = Arc::new(LoadOnce::<GatedDrop>::default());
        let (drop_entered, drop_gate, dropped) = load_gated(&once);

        let (rel_tx, rel_rx) = mpsc::channel();
        let releaser = {
            let once = Arc::clone(&once);
            thread::spawn(move || rel_tx.send(once.release()).unwrap())
        };
        drop_entered.recv_timeout(Duration::from_secs(5)).unwrap();

        let (close_tx, close_rx) = mpsc::channel();
        let closer = {
            let once = Arc::clone(&once);
            thread::spawn(move || close_tx.send(once.close()).unwrap())
        };
        assert!(
            close_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "close waits for release destruction before returning"
        );
        assert!(!dropped.load(Ordering::SeqCst), "not yet destroyed");

        drop_gate.send(()).unwrap();
        assert_eq!(
            rel_rx.recv_timeout(Duration::from_secs(5)),
            Ok(true),
            "release freed the value"
        );
        assert_eq!(
            close_rx.recv_timeout(Duration::from_secs(5)),
            Ok(false),
            "close returns after destruction completes"
        );
        assert!(
            dropped.load(Ordering::SeqCst),
            "destruction completed before close returned"
        );
        releaser.join().unwrap();
        closer.join().unwrap();

        // Cell is now terminally closed.
        let mut loaded_again = false;
        let err = once
            .with(
                &mut || -> Result<GatedDrop, PortError> {
                    loaded_again = true;
                    Err(PortError("unreachable".into()))
                },
                &mut |_| Ok(()),
            )
            .unwrap_err();
        assert_eq!(err, shut(), "closed after racing release");
        assert!(!loaded_again, "loader never invoked after close");
    }
}
