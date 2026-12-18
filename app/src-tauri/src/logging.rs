/// Size-bounded rotating log writer so `~/.agverse/logs/agent.log` never grows
/// unboundedly on disk (10 MB active file + 1 `.1` rotated backup = 20 MB cap).
pub(crate) struct RotatingLogWriter {
    path: std::path::PathBuf,
    file: std::fs::File,
    written: u64,
    max_bytes: u64,
}

impl RotatingLogWriter {
    const MAX_BYTES: u64 = 10 * 1024 * 1024;

    pub(crate) fn open(path: std::path::PathBuf) -> std::io::Result<Self> {
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() >= Self::MAX_BYTES {
                let backup = path.with_extension("log.1");
                let _ = std::fs::rename(&path, &backup);
            }
        }
        let file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            file,
            written,
            max_bytes: Self::MAX_BYTES,
        })
    }

    fn rotate_if_needed(&mut self) -> std::io::Result<()> {
        use std::io::Write;
        if self.written < self.max_bytes {
            return Ok(());
        }
        let _ = self.file.flush();
        let backup = self.path.with_extension("log.1");
        let _ = std::fs::rename(&self.path, &backup);
        self.file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.path)?;
        self.written = 0;
        Ok(())
    }
}

impl std::io::Write for RotatingLogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.rotate_if_needed();
        let n = self.file.write(buf)?;
        self.written = self.written.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}
