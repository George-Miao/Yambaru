use std::fs::{self, File, Metadata};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags, open};
use toml::{Table, Value};

use super::invalid;

#[cfg(test)]
mod tests;

const FILE_BYTES: u64 = 64 * 1024;
const TOTAL_BYTES: u64 = 256 * 1024;
const MAX_FILES: usize = 32;
const MAX_DEPTH: usize = 8;

// The caller runs the whole transaction on one blocking worker.
pub(super) fn load<T>(
    path: &Path,
    prepare: impl FnOnce(Table) -> io::Result<T>,
) -> io::Result<(T, Vec<Input>)> {
    let mut layers = Layers::default();
    let mut table = Table::new();
    layers.visit(path.to_owned(), &mut table)?;
    let profile = prepare(table)?;
    Ok((profile, layers.inputs))
}

#[derive(Default)]
struct Layers {
    active: Vec<(u64, u64)>,
    inputs: Vec<Input>,
    bytes: u64,
}

impl Layers {
    fn visit(&mut self, path: PathBuf, merged: &mut Table) -> io::Result<()> {
        if self.active.len() == MAX_DEPTH {
            return Err(invalid("config nesting exceeds 8 files"));
        }
        if self.active.len() + self.inputs.len() == MAX_FILES {
            return Err(invalid("config exceeds 32 files"));
        }
        let input = Input::read(path, |before| {
            if !before.is_file() || before.len() > FILE_BYTES {
                return Err(invalid("expected a regular config file of at most 64 KiB"));
            }
            if self.active.contains(&(before.dev(), before.ino())) {
                return Err(invalid("config include cycle"));
            }
            self.bytes += before.len();
            if self.bytes > TOTAL_BYTES {
                return Err(invalid("config exceeds 256 KiB in total"));
            }
            Ok(())
        })?;
        // Syntax errors can quote private binding values or mode names.
        let mut table: Table =
            toml::from_slice(&input.bytes).map_err(|error| match error.span() {
                Some(span) => invalid(format_args!("invalid TOML at byte {}", span.start)),
                None => invalid("invalid TOML"),
            })?;
        if table.get("version").and_then(Value::as_integer) != Some(1) {
            return Err(invalid("expected config version 1"));
        }

        if let Some(include) = table.remove("include") {
            let Value::Array(paths) = include else {
                return Err(invalid("expected an array of include paths"));
            };
            // Only ancestors can form cycles. Shared leaves apply again in list
            // order.
            self.active.push((input.before.dev(), input.before.ino()));
            for value in paths {
                let name = value
                    .as_str()
                    .filter(|name| !name.trim().is_empty())
                    .ok_or_else(|| invalid("expected a nonblank include path"))?;
                self.visit(input.path.with_file_name(name), merged)
                    .map_err(|error| {
                        io::Error::new(error.kind(), format!("include {name:?}: {error}"))
                    })?;
            }
            self.active.pop();
        }
        merge(merged, table)?;
        self.inputs.push(input);
        Ok(())
    }
}

fn merge(base: &mut Table, layer: Table) -> io::Result<()> {
    if base.is_empty() {
        *base = layer;
        return Ok(());
    }
    for (key, value) in layer {
        let Some(old) = base.get_mut(&key) else {
            base.insert(key, value);
            continue;
        };
        match (old, value) {
            (Value::Table(base), Value::Table(layer)) => merge(base, layer)?,
            (Value::Table(_), _) | (_, Value::Table(_)) => {
                return Err(invalid("conflicting table and value across config layers"));
            }
            (old, value) => *old = value,
        }
    }
    Ok(())
}

pub(super) struct Input {
    path: PathBuf,
    file: File,
    before: Metadata,
    pub(super) bytes: Vec<u8>,
}

impl Input {
    // Even a nonblocking read open can wake a FIFO writer. Pin the target
    // without opening it for I/O, then reopen only the admitted inode.
    pub(super) fn read(
        path: PathBuf,
        admit: impl FnOnce(&Metadata) -> io::Result<()>,
    ) -> io::Result<Self> {
        let pin = File::from(open(&path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?);
        let before = pin.metadata()?;
        admit(&before)?;
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(format!("/proc/self/fd/{}", pin.as_raw_fd()))?;
        let mut bytes = vec![0; before.len() as usize];
        file.read_exact_at(&mut bytes, 0)?;
        Ok(Self {
            path,
            file,
            before,
            bytes,
        })
    }

    fn changed(&self) -> io::Error {
        invalid(format_args!(
            "{}: configuration changed while loading",
            self.path.display()
        ))
    }

    // Same-size edits can share a timestamp. Compare the full pinned file.
    pub(super) fn verify_bytes(&self) -> io::Result<()> {
        let mut buf = [0; 8192];
        for (index, chunk) in self.bytes.chunks(buf.len()).enumerate() {
            let offset = (index * buf.len()) as u64;
            let current = &mut buf[..chunk.len()];
            self.file.read_exact_at(current, offset)?;
            if current != chunk {
                return Err(self.changed());
            }
        }
        Ok(())
    }

    pub(super) fn verify_path(&self) -> io::Result<()> {
        let after = fs::metadata(&self.path)?;
        let before = &self.before;
        if before.dev() != after.dev()
            || before.ino() != after.ino()
            || before.len() != after.len()
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
        {
            return Err(self.changed());
        }
        Ok(())
    }
}
