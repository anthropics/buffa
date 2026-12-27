//! Runs independent parts of one generation on several threads.
//!
//! The output does not depend on the number of threads: each job writes to its
//! own [`JobOutput`], and the caller reads those in job order.

extern crate proc_macro;

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::context::CodeGenContext;
use crate::{CodeGenError, CodeGenWarning};

/// The stack of a worker thread. `syn` and `prettyplease` recurse with the
/// nesting of the generated code, and the default for a spawned thread is a
/// quarter of what the main thread has on most platforms.
const STACK_SIZE: usize = 8 * 1024 * 1024;

/// The least work, in [`Job::weight`] units, that is worth one more thread. A
/// unit takes about 0.1 ms, and a thread has to copy the context first.
const MIN_WEIGHT_PER_WORKER: usize = 100;

/// One part of a generation that reads nothing another part produces.
pub(crate) trait Job: Sync {
    /// What the job produces. A job that fails keeps what it did before that.
    type Output: Default + Send;

    /// How much code the job generates, roughly in descriptor elements.
    fn weight(&self) -> usize;

    fn run(&self, ctx: &CodeGenContext, out: &mut Self::Output) -> Result<(), CodeGenError>;
}

/// What one [`Job`] left behind.
pub(crate) struct JobOutput<T> {
    pub output: T,
    pub result: Result<(), CodeGenError>,
    pub warnings: Vec<CodeGenWarning>,
}

/// The contexts of the threads of one generation, one for each thread.
pub(crate) struct Workers<'a> {
    contexts: Vec<CodeGenContext<'a>>,
}

impl<'a> Workers<'a> {
    /// `count` workers, one of which is the calling thread.
    ///
    /// `ctx` must have no warnings left to take, because each worker takes the
    /// warnings of its own jobs.
    pub(crate) fn new(ctx: CodeGenContext<'a>, count: usize) -> Self {
        let mut contexts: Vec<_> = (1..count).map(|_| ctx.fork()).collect();
        contexts.push(ctx);
        Self { contexts }
    }

    /// Run `jobs` and return their outputs in the same order. After a failed
    /// job the list ends: later jobs may not have run, and the caller has to
    /// report the first failure, as a generation on one thread does.
    pub(crate) fn run<J: Job>(&mut self, jobs: &[J]) -> Vec<JobOutput<J::Output>> {
        // The heaviest first, so that no thread starts a long job when the
        // others are done.
        let mut order: Vec<(usize, usize)> = jobs.iter().map(Job::weight).enumerate().collect();
        order.sort_by_key(|&(_, weight)| core::cmp::Reverse(weight));
        let next = AtomicUsize::new(0);
        let first_failed = AtomicUsize::new(usize::MAX);

        let work = |ctx: &CodeGenContext| {
            let mut done = Vec::new();
            while let Some(&(at, _)) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                if at > first_failed.load(Ordering::Relaxed) {
                    continue;
                }
                let mut output = J::Output::default();
                let result = jobs[at].run(ctx, &mut output);
                if result.is_err() {
                    first_failed.fetch_min(at, Ordering::Relaxed);
                }
                let warnings = ctx.take_warnings();
                done.push((
                    at,
                    JobOutput {
                        output,
                        result,
                        warnings,
                    },
                ));
            }
            done
        };

        let (own, others) = self
            .contexts
            .split_last_mut()
            .expect("there is always a context for the calling thread");
        let mut done = std::thread::scope(|scope| {
            let threads: Vec<_> = others
                .iter_mut()
                // A thread that cannot start leaves its share to the others.
                .filter_map(|ctx| {
                    let work = &work;
                    std::thread::Builder::new()
                        .name("buffa-codegen".into())
                        .stack_size(STACK_SIZE)
                        .spawn_scoped(scope, move || work(ctx))
                        .ok()
                })
                .collect();
            let mut done = work(own);
            for thread in threads {
                match thread.join() {
                    Ok(part) => done.extend(part),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            done
        });
        done.sort_by_key(|&(at, _)| at);
        let first_failed = first_failed.into_inner();
        done.into_iter()
            .take_while(|&(at, _)| at <= first_failed)
            .map(|(_, output)| output)
            .collect()
    }
}

/// The number of threads worth using for at most `jobs` jobs at a time that
/// weigh `weight` together: up to one for each core, and in a build script no
/// more than the jobs that Cargo was told to run. One inside a procedural
/// macro, where tokens belong to the macro's own thread.
pub(crate) fn count_for(jobs: usize, weight: usize) -> usize {
    let useful = jobs.min(weight / MIN_WEIGHT_PER_WORKER);
    if useful <= 1 || proc_macro::is_available() {
        return 1;
    }
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let cargo_jobs = std::env::var("NUM_JOBS")
        .ok()
        .and_then(|jobs| jobs.parse().ok())
        .unwrap_or(usize::MAX);
    useful.min(cores).min(cargo_jobs).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CodeGenConfig;

    /// Records its number and warns once, then fails if it is told to.
    struct Numbered {
        number: usize,
        fails: bool,
    }

    impl Job for Numbered {
        type Output = usize;

        fn weight(&self) -> usize {
            self.number
        }

        fn run(&self, ctx: &CodeGenContext, out: &mut usize) -> Result<(), CodeGenError> {
            *out = self.number;
            ctx.warn(CodeGenWarning::ExcludePackageMatchedNothing {
                package: self.number.to_string(),
            });
            if self.fails {
                return Err(CodeGenError::FileNotFound(self.number.to_string()));
            }
            Ok(())
        }
    }

    fn run(workers: usize, failing: &[usize]) -> Vec<(usize, bool, Vec<CodeGenWarning>)> {
        let config = CodeGenConfig::default();
        let ctx = CodeGenContext::new(&[], &config, &[]);
        let jobs: Vec<_> = (0..50)
            .map(|number| Numbered {
                number,
                fails: failing.contains(&number),
            })
            .collect();
        Workers::new(ctx, workers)
            .run(&jobs)
            .into_iter()
            .map(|job| (job.output, job.result.is_ok(), job.warnings))
            .collect()
    }

    #[test]
    fn outputs_and_warnings_keep_the_order_of_the_jobs() {
        for workers in [1, 4] {
            let done = run(workers, &[]);
            assert_eq!(done.len(), 50);
            for (at, (output, ok, warnings)) in done.into_iter().enumerate() {
                assert_eq!((output, ok), (at, true));
                let package = at.to_string();
                assert_eq!(
                    warnings,
                    [CodeGenWarning::ExcludePackageMatchedNothing { package }]
                );
            }
        }
    }

    #[test]
    fn the_list_ends_at_the_first_failure() {
        for workers in [1, 4] {
            let done = run(workers, &[31, 7, 40]);
            assert_eq!(done.len(), 8);
            assert!(done[..7].iter().all(|(_, ok, _)| *ok));
            assert!(!done[7].1);
        }
    }

    #[test]
    fn little_work_stays_on_one_thread() {
        assert_eq!(count_for(1, 1_000_000), 1);
        assert_eq!(count_for(50, MIN_WEIGHT_PER_WORKER), 1);
        assert_eq!(count_for(0, 0), 1);
    }
}
