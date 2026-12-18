//! Read the local startup task when Settings is opened or refreshed.

use windows::{
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, RPC_E_CHANGED_MODE,
            SCHED_S_TASK_HAS_NOT_RUN, SYSTEMTIME,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            TaskScheduler::{
                ITaskService, TASK_STATE_DISABLED, TASK_STATE_QUEUED, TASK_STATE_READY,
                TASK_STATE_RUNNING, TaskScheduler,
            },
            Variant::VariantTimeToSystemTime,
        },
    },
    core::{BSTR, VARIANT},
};

struct ComApartment(bool);

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: This thread successfully initialized COM for this guard.
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) fn summary() -> String {
    match query() {
        Ok(Some(status)) => status,
        Ok(None) => "Startup task is not installed.".into(),
        Err(error) => {
            tracing::warn!(%error, "Could not read startup recovery status");
            "Windows Task Scheduler status is unavailable.".into()
        }
    }
}

fn query() -> windows::core::Result<Option<String>> {
    // SAFETY: The COM references stay on this initialized thread and drop
    // before the guard. RPC_E_CHANGED_MODE means COM already has an apartment.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if init != RPC_E_CHANGED_MODE {
            init.ok()?;
        }
        let _apartment = ComApartment(init.is_ok());
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let local = VARIANT::default();
        service.Connect(&local, &local, &local, &local)?;
        let folder = service.GetFolder(&BSTR::from("\\"))?;
        let task = match folder.GetTask(&BSTR::from("Focuser")) {
            Ok(task) => task,
            Err(error)
                if [
                    ERROR_FILE_NOT_FOUND.to_hresult(),
                    ERROR_PATH_NOT_FOUND.to_hresult(),
                ]
                .contains(&error.code()) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let state = match task.State()? {
            TASK_STATE_DISABLED => "Disabled",
            TASK_STATE_QUEUED => "Queued",
            TASK_STATE_READY => "Ready",
            TASK_STATE_RUNNING => "Running",
            _ => "Unknown state",
        };
        let settings = task.Definition()?.Settings()?;
        let mut count = 0;
        settings.RestartCount(&mut count)?;
        let mut interval = BSTR::new();
        if count > 0 {
            settings.RestartInterval(&mut interval)?;
        }
        let policy = describe_policy(count, &interval.to_string());
        let result = task.LastTaskResult()?;
        let last_run = if result == SCHED_S_TASK_HAS_NOT_RUN.0 {
            "The startup task has never run.".into()
        } else {
            let time = task.LastRunTime()?;
            let mut date = SYSTEMTIME::default();
            if time > 0.0 && VariantTimeToSystemTime(time, &mut date) != 0 {
                format!(
                    "Last run {:04}-{:02}-{:02} {:02}:{:02} · Result 0x{:08X}",
                    date.wYear, date.wMonth, date.wDay, date.wHour, date.wMinute, result as u32,
                )
            } else {
                format!("Last run time unavailable · Result 0x{:08X}", result as u32)
            }
        };
        Ok(Some(format!("{state} · {policy}\n{last_run}")))
    }
}

fn describe_policy(count: i32, interval: &str) -> String {
    if count <= 0 {
        return "Recovery is off".into();
    }
    let attempts = if count == 1 { "attempt" } else { "attempts" };
    let delay = if interval == "PT1M" {
        "1 minute"
    } else if interval.is_empty() {
        "interval unavailable"
    } else {
        interval
    };
    format!("{count} restart {attempts} · {delay} between attempts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_installed_recovery_policy() {
        assert_eq!(describe_policy(0, ""), "Recovery is off");
        assert_eq!(
            describe_policy(3, "PT1M"),
            "3 restart attempts · 1 minute between attempts"
        );
    }
}
