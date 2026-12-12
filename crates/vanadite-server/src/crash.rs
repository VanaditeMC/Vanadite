//! Crash reports written on panics.

use std::path::{Path, PathBuf};

/// Installs a panic hook that writes `crash-reports/crash-<time>.txt` and then runs the
/// previous hook (which prints the panic).
pub fn install(dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let report = format!(
            "Vanadite crash report\n\
             =====================\n\n\
             Time (UTC): {}\n\
             Vanadite: {}\n\
             Minecraft: {} (protocol {})\n\
             OS: {} {}\n\
             Thread: {}\n\n\
             Panic: {info}\n\n\
             Backtrace:\n{}\n",
            timestamp(" ", ":"),
            env!("CARGO_PKG_VERSION"),
            vanadite_data::GAME_VERSION,
            vanadite_data::PROTOCOL_VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH,
            thread.name().unwrap_or("<unnamed>"),
            std::backtrace::Backtrace::force_capture(),
        );
        match write_report(&dir, &report) {
            Ok(path) => eprintln!("A crash report was written to {}", path.display()),
            Err(e) => eprintln!("Could not write crash report: {e}"),
        }
        previous(info);
    }));
}

fn write_report(dir: &Path, report: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let mut path = dir.join(format!("crash-{}.txt", timestamp("_", "-")));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("crash-{}-{n}.txt", timestamp("_", "-")));
        n += 1;
    }
    std::fs::write(&path, report)?;
    Ok(path)
}

/// Current UTC time as `YYYY-MM-DD<sep>HH<tsep>MM<tsep>SS`.
pub fn timestamp(sep: &str, tsep: &str) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}{sep}{:02}{tsep}{:02}{tsep}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_796), (2026, 12, 9));
    }
}
