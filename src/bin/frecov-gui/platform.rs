//! Small platform helpers: elevation, clocks and duration formatting.

use super::*;

/// Start an elevated copy (Windows shows the UAC prompt) and wait for the answer.
/// Ok once the new process is running; Err if the prompt was declined or it failed.
pub(crate) fn relaunch_as_admin(source: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let q = |s: &str| s.replace('\'', "''");
    let args = if source.is_empty() {
        String::new()
    } else {
        // inner double quotes keep paths with spaces as one argument
        format!(" -ArgumentList '\"{}\"'", q(source))
    };
    let script = format!(
        "try {{ Start-Process -FilePath '{}' -Verb RunAs{args} -ErrorAction Stop; exit 0 }} catch {{ exit 1 }}",
        q(&exe.display().to_string())
    );
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    match cmd.status() {
        Ok(st) if st.success() => Ok(()),
        Ok(_) => Err("the Windows prompt was cancelled".into()),
        Err(e) => Err(format!("could not run PowerShell: {e}")),
    }
}

pub(crate) fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, s / 60 % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Local wall-clock time for log lines.
#[cfg(windows)]
pub(crate) fn clock() -> String {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        dow: u16,
        day: u16,
        hour: u16,
        min: u16,
        sec: u16,
        ms: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(t: *mut SystemTime);
    }
    let mut t = SystemTime::default();
    // SAFETY: GetLocalTime only writes a SYSTEMTIME into the pointer we pass.
    unsafe { GetLocalTime(&mut t) };
    format!("{:02}:{:02}:{:02}", t.hour, t.min, t.sec)
}

#[cfg(not(windows))]
pub(crate) fn clock() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    fmt_unix(t as i64)[11..].to_string()
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
