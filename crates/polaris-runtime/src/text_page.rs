//! Bounded UTF-8 reads shared by the role executor and the read-only project probe.
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileRevision {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl FileRevision {
    pub(crate) fn read(meta: &std::fs::Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

pub(crate) struct TextPage {
    pub(crate) text: String,
    pub(crate) total: usize,
    pub(crate) revision: FileRevision,
}

pub(crate) fn read(path: &Path, offset: usize, limit: usize) -> io::Result<TextPage> {
    use std::io::{Read, Seek, SeekFrom};
    let mut options = std::fs::File::options();
    options.read(true);
    // Opening a named pipe can block indefinitely before metadata is
    // available. Nonblocking mode has no effect on regular files.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let mut file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    let total = usize::try_from(meta.len()).map_err(io::Error::other)?;
    let remaining = total.checked_sub(offset).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Offset {offset} is past EOF ({total} bytes). Use a smaller offset or inspect for a line start."),
        )
    })?;
    let count = limit.min(remaining);
    file.seek(SeekFrom::Start(offset as u64))?;
    let mut data = Vec::new();
    (&mut file).take(count as u64).read_to_end(&mut data)?;
    let revision = FileRevision::read(&meta)?;
    if data.len() != count || FileRevision::read(&file.metadata()?)? != revision {
        return Err(io::Error::other(
            "File changed during read, retry the requested range.",
        ));
    }
    if offset > 0 && data.first().is_some_and(|byte| byte & 0xc0 == 0x80) {
        // Only the error path probes outside the requested range. Do not
        // silently shift the page or return a receipt for bytes not requested.
        let start = offset.saturating_sub(3);
        let mut bytes = [0u8; 7];
        let sample = &mut bytes[..7.min(total - start)];
        file.seek(SeekFrom::Start(start as u64))?;
        file.read_exact(sample)?;
        let mut message = format!("Invalid UTF-8 byte offset {offset}.");
        if let Some(i) = sample[..offset - start]
            .iter()
            .rposition(|b| b & 0xc0 != 0x80)
        {
            let end = (offset - start + 1..=sample.len())
                .find(|&end| std::str::from_utf8(&sample[i..end]).is_ok());
            if end.is_some() && FileRevision::read(&file.metadata()?)? == revision {
                message.push_str(&format!(
                    " Retry with offset={} at the character start.",
                    start + i
                ));
            }
        }
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    }
    let text = match String::from_utf8(data) {
        Ok(text) => text,
        Err(error) if count < remaining && error.utf8_error().error_len().is_none() => {
            let end = error.utf8_error().valid_up_to();
            let mut data = error.into_bytes();
            data.truncate(end);
            String::from_utf8(data).expect("validated UTF-8 prefix")
        }
        Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
    };
    if remaining != 0 && text.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Insufficient room for the next UTF-8 character. Increase max_bytes or free context."));
    }
    Ok(TextPage {
        text,
        total,
        revision,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn refuses_a_named_pipe_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fifo");
        assert!(std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let error = read(&path, 0, 1).err().map(|error| error.kind());
            let _ = send.send(error);
        });
        assert_eq!(
            recv.recv_timeout(std::time::Duration::from_secs(3))
                .unwrap(),
            Some(io::ErrorKind::InvalidInput)
        );
    }
}
