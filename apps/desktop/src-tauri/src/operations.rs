//! Serialize writes, update installation and restart at the command boundary.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[derive(Default, Eq, PartialEq)]
enum Activity {
    #[default]
    Idle,
    Converting,
    FinishingForExit,
    Downloading,
    Installing,
    Installed,
    Exiting,
}

#[derive(Default)]
pub struct Operations {
    activity: Mutex<Activity>,
    pub cancel: AtomicBool,
}

impl Operations {
    fn begin(&self, next: Activity) -> Result<(), &'static str> {
        let mut current = self.activity.lock().expect("activity lock");
        if *current != Activity::Idle
            && !(*current == Activity::Installed && next == Activity::Exiting)
        {
            return Err("operation-in-progress");
        }
        if next == Activity::Converting {
            self.cancel.store(false, Ordering::Relaxed);
        }
        *current = next;
        Ok(())
    }

    pub fn begin_batch(&self) -> Result<(), &'static str> {
        self.begin(Activity::Converting)
    }

    pub fn begin_install(&self) -> Result<InstallGuard<'_>, &'static str> {
        self.begin(Activity::Downloading)?;
        Ok(InstallGuard(self))
    }

    pub fn begin_restart(&self) -> Result<(), &'static str> {
        self.begin(Activity::Exiting)
    }

    /// Called only after all the worker threads have joined.
    pub fn finish_batch(&self) -> bool {
        let mut current = self.activity.lock().expect("activity lock");
        let exit = *current == Activity::FinishingForExit;
        *current = if exit {
            Activity::Exiting
        } else {
            Activity::Idle
        };
        exit
    }

    /// Never wait for workers on the UI thread. The last worker may need it to
    /// deliver progress. The batch owner requests exit again when writes are safe.
    pub fn defer_close(&self) -> bool {
        let mut current = self.activity.lock().expect("activity lock");
        match *current {
            Activity::Converting => {
                self.cancel.store(true, Ordering::Relaxed);
                *current = Activity::FinishingForExit;
                true
            }
            Activity::Installing | Activity::FinishingForExit => {
                *current = Activity::FinishingForExit;
                true
            }
            _ => {
                *current = Activity::Exiting;
                false
            }
        }
    }
}

/// A failed or cancelled download releases its slot before any installation starts.
pub struct InstallGuard<'a>(&'a Operations);

impl InstallGuard<'_> {
    /// Atomically arbitrate a close request against starting replacement on disk.
    pub fn start_write(&self) -> Result<(), &'static str> {
        let mut current = self.0.activity.lock().expect("activity lock");
        if *current != Activity::Downloading {
            return Err("app-closing");
        }
        *current = Activity::Installing;
        Ok(())
    }

    /// Return true if a deferred close should be resumed, including after a write error.
    pub fn finish(self, success: bool) -> bool {
        let mut current = self.0.activity.lock().expect("activity lock");
        let exit = *current == Activity::FinishingForExit;
        *current = if exit {
            Activity::Exiting
        } else if success {
            Activity::Installed
        } else {
            Activity::Idle
        };
        exit
    }
}

impl Drop for InstallGuard<'_> {
    fn drop(&mut self) {
        let mut current = self.0.activity.lock().expect("activity lock");
        if *current == Activity::Downloading {
            *current = Activity::Idle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_and_restart_wait_for_the_batch_and_vice_versa() {
        let ops = Operations::default();
        ops.begin_batch().unwrap();
        assert!(ops.begin_install().is_err());
        assert!(ops.begin_restart().is_err());
        assert!(ops.begin_batch().is_err());
        assert!(!ops.finish_batch());
        {
            let _install = ops.begin_install().unwrap();
            assert!(ops.begin_batch().is_err());
            assert!(ops.begin_restart().is_err());
        }
        ops.begin_restart().unwrap();
        assert!(ops.begin_batch().is_err());
    }

    #[test]
    fn close_cancels_the_queue_and_waits_for_workers_before_exiting() {
        let ops = Operations::default();
        ops.begin_batch().unwrap();
        assert!(ops.defer_close());
        assert!(ops.cancel.load(Ordering::Relaxed));
        assert!(ops.defer_close());
        assert!(ops.begin_restart().is_err());
        assert!(ops.finish_batch());
        assert!(!ops.defer_close());
        assert!(ops.begin_batch().is_err());
    }

    #[test]
    fn cancelled_batch_does_not_cancel_the_next_one() {
        let ops = Operations::default();
        ops.begin_batch().unwrap();
        ops.cancel.store(true, Ordering::Relaxed);
        assert!(ops.begin_batch().is_err());
        assert!(ops.cancel.load(Ordering::Relaxed));
        assert!(!ops.finish_batch());
        ops.begin_batch().unwrap();
        assert!(!ops.cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn closing_during_installation_waits_for_the_write() {
        for success in [true, false] {
            let ops = Operations::default();
            let install = ops.begin_install().unwrap();
            install.start_write().unwrap();
            assert!(ops.defer_close());
            assert!(ops.defer_close());
            assert!(ops.begin_batch().is_err());
            assert!(install.finish(success));
            assert!(!ops.defer_close());
            assert!(ops.begin_batch().is_err());
        }
    }

    #[test]
    fn closing_during_download_prevents_starting_installation() {
        let ops = Operations::default();
        let install = ops.begin_install().unwrap();
        assert!(!ops.defer_close());
        assert!(install.start_write().is_err());
        drop(install);
        assert!(ops.begin_batch().is_err());
    }

    #[test]
    fn failed_install_allows_a_new_batch() {
        let ops = Operations::default();
        let install = ops.begin_install().unwrap();
        install.start_write().unwrap();
        assert!(!install.finish(false));
        ops.begin_batch().unwrap();
    }

    #[test]
    fn successful_install_prevents_a_new_batch_until_restart() {
        let ops = Operations::default();
        let install = ops.begin_install().unwrap();
        install.start_write().unwrap();
        assert!(!install.finish(true));
        assert!(ops.begin_batch().is_err());
        assert!(ops.begin_install().is_err());
        ops.begin_restart().unwrap();
    }
}
