//! Daily log files under `<data_dir>/log`, named as Jellyfin names its
//! own (`log_20261204.log`), so the dashboard's Logs page lists them. The
//! "Clean Log Directory" task deletes old ones.

use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;

struct Open {
    day: NaiveDate,
    file: File,
}

/// A writer that starts a new file each local day. Cheap to clone.
#[derive(Clone)]
pub struct DailyFile {
    dir: PathBuf,
    open: Arc<Mutex<Option<Open>>>,
}

impl DailyFile {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            open: Arc::default(),
        }
    }
}

impl Write for DailyFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let today = chrono::Local::now().date_naive();
        let mut open = self.open.lock().map_err(|_| io::Error::other("log lock"))?;
        if open.as_ref().is_none_or(|o| o.day != today) {
            std::fs::create_dir_all(&self.dir)?;
            let path = self.dir.join(format!("log_{}.log", today.format("%Y%m%d")));
            let file = File::options().create(true).append(true).open(path)?;
            *open = Some(Open { day: today, file });
        }
        match open.as_mut() {
            Some(o) => o.file.write(buf),
            None => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.open.lock() {
            Ok(mut o) => o.as_mut().map_or(Ok(()), |o| o.file.flush()),
            Err(_) => Ok(()),
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for DailyFile {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_todays_file() {
        let dir = std::env::temp_dir().join(format!("jf-log-{}", std::process::id()));
        let mut w = DailyFile::new(dir.clone());
        w.write_all(b"hello\n").unwrap();
        w.flush().unwrap();
        let name = format!("log_{}.log", chrono::Local::now().format("%Y%m%d"));
        assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), "hello\n");
        let _ = std::fs::remove_dir_all(dir);
    }
}
