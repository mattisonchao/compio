//! A simulation build tells the scheduler where each task was spawned; other
//! builds keep `SpawnMeta` zero-sized.

#[cfg(not(any(compio_sim, feature = "console")))]
#[test]
fn spawn_meta_stays_zero_sized() {
    assert_eq!(std::mem::size_of::<compio_executor::SpawnMeta>(), 0);
}

#[cfg(compio_sim)]
mod sim {
    use std::{
        panic::Location,
        sync::{Arc, Mutex},
    };

    use compio_executor::{
        Executor, ExecutorConfig, Runnable, Scheduler, SchedulerFactory, SpawnMeta, TaskKey,
    };

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Event {
        Spawned(TaskKey, Option<(&'static str, u32)>),
        Schedule(TaskKey),
    }

    type Log = Arc<Mutex<Vec<Event>>>;

    struct Fifo {
        queue: std::collections::VecDeque<TaskKey>,
        log: Log,
    }

    impl Scheduler for Fifo {
        fn schedule(&mut self, task: Runnable) {
            self.log.lock().unwrap().push(Event::Schedule(task.key));
            self.queue.push_back(task.key);
        }

        fn next(&mut self) -> Option<TaskKey> {
            self.queue.pop_front()
        }

        fn spawned(&mut self, key: TaskKey, location: Option<&'static Location<'static>>) {
            self.log
                .lock()
                .unwrap()
                .push(Event::Spawned(key, location.map(|l| (l.file(), l.line()))));
        }
    }

    fn executor() -> (Executor, Log) {
        let log = Log::default();
        let factory_log = log.clone();
        let exe = Executor::with_config(ExecutorConfig {
            scheduler: Some(SchedulerFactory::new(move || {
                Box::new(Fifo {
                    queue: Default::default(),
                    log: factory_log.clone(),
                })
            })),
            ..Default::default()
        });
        (exe, log)
    }

    #[test]
    fn spawned_reports_the_caller_before_the_first_schedule() {
        let (exe, log) = executor();
        let line = line!() + 1;
        let a = exe.spawn(async {});
        let b = exe.spawn_at(async {}, SpawnMeta::untracked());
        while exe.tick() {}
        assert!(a.is_finished() && b.is_finished());

        let log = log.lock().unwrap();
        let Event::Spawned(ka, Some((file, at))) = log[0] else {
            panic!("first event is not the spawn of a: {log:?}");
        };
        assert!(file.ends_with("spawn_location.rs"), "{file}");
        assert_eq!(at, line);
        assert_eq!(log[1], Event::Schedule(ka));
        let Event::Spawned(kb, None) = log[2] else {
            panic!("an untracked task has a location: {log:?}");
        };
        assert_eq!(log[3], Event::Schedule(kb));
        let spawns = log
            .iter()
            .filter(|e| matches!(e, Event::Spawned(..)))
            .count();
        assert_eq!(spawns, 2);
    }
}
