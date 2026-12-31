use std::io;
use std::path::{Path, PathBuf};

use yambaru_wayland::Calibration;

use super::include::Input;
use super::invalid;

const MAX_PROFILES: usize = 16;
const TOTAL_BYTES: u64 = 16 * 1024 * 1024;

// Charge each effective connector, even if disconnected or sharing a path.
// Only the decoded calibration survives this configuration transaction.
#[derive(Default)]
pub(super) struct Profiles {
    inputs: Vec<Input>,
    bytes: u64,
}

impl Profiles {
    pub(super) fn load(
        &mut self,
        path: String,
        stage: &mut &'static str,
    ) -> io::Result<Calibration> {
        if self.inputs.len() == MAX_PROFILES {
            *stage = "at most 16 output icc_profile settings are allowed";
            return Err(invalid(*stage));
        }
        if !Path::new(&path).is_absolute() || path.len() > 4096 || path.contains('\0') {
            *stage = "icc_profile requires an absolute path of at most 4096 bytes without NUL";
            return Err(invalid(*stage));
        }
        *stage =
            "check output icc_profile files (regular files, at most 4 MiB each and 16 MiB total)";
        let input = read(path.into(), &mut self.bytes).map_err(|error| {
            io::Error::new(error.kind(), format!("reading output icc_profile: {error}"))
        })?;
        *stage = "invalid or unsupported icc_profile (expected an RGB display ICC matrix and tone \
                  curves)";
        let calibration = Calibration::from_icc(&input.bytes).map_err(|_| invalid(*stage))?;
        self.inputs.push(input);
        Ok(calibration)
    }

    pub(super) fn verify(&self, check: fn(&Input) -> io::Result<()>) -> io::Result<()> {
        self.inputs.iter().try_for_each(check)
    }
}

fn read(path: PathBuf, total: &mut u64) -> io::Result<Input> {
    Input::read(path, |before| {
        if !before.is_file() || before.len() > Calibration::MAX_BYTES as u64 {
            return Err(invalid("expected a regular file of at most 4 MiB"));
        }
        *total += before.len();
        if *total > TOTAL_BYTES {
            return Err(invalid("ICC profiles exceed 16 MiB in total"));
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_reads_count_against_the_aggregate_byte_limit() {
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(4 * 1024 * 1024).unwrap();
        let mut total = 0;
        for _ in 0..4 {
            read(file.path().to_owned(), &mut total).unwrap();
        }
        file.as_file().set_len(1).unwrap();
        let error = read(file.path().to_owned(), &mut total).err().unwrap();
        assert!(error.to_string().contains("16 MiB"), "{error}");
    }
}
