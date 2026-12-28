use std::fmt::Display;
use std::path::Path;
use std::str::{FromStr, SplitAsciiWhitespace};
use std::{fs, io};

use yambaru_wayland::Trackpad;

use crate::Clock;

#[derive(Debug, PartialEq)]
pub struct Replay {
    pub seed: u64,
    pub state: State,
    pub effects: Vec<Motion>,
}

#[derive(Debug, Default, PartialEq)]
pub struct State {
    pub revision: u64,
    pub time_us: u64,
    pub resolution: Option<f64>,
    pub position: (f64, f64),
}

/// One relative motion effect, with its original unaccelerated device counts.
#[derive(Debug, PartialEq)]
pub struct Motion {
    pub revision: u64,
    pub time_us: u64,
    pub raw: (f64, f64),
    pub delta: (f64, f64),
}

/// Replay `seed N` followed by `time_us action [args]` lines in file order.
/// `pad` and `recalibrate` take X counts/mm; `resume` and `remove` take no
/// arguments. `motion dx dy` supplies unaccelerated counts. Only `sample
/// amplitude` draws from the seeded generator, one value per axis in
/// `[-amplitude, amplitude)` counts.
///
/// Returns a read error or `InvalidData` for malformed or out-of-order input.
pub fn replay(path: &Path) -> io::Result<Replay> {
    fs::read_to_string(path)?.parse()
}

impl FromStr for Replay {
    type Err = io::Error;

    fn from_str(trace: &str) -> io::Result<Self> {
        let mut records = trace.lines().enumerate().filter_map(|(index, line)| {
            let text = line.split_once('#').map_or(line, |(text, _)| text).trim();
            (!text.is_empty()).then(|| Record {
                line: index + 1,
                fields: text.split_ascii_whitespace(),
            })
        });
        let mut header = records
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing seed"))?;
        if header.word()? != "seed" {
            return Err(header.invalid("expected seed N"));
        }
        let seed = header.integer()?;
        header.finish()?;
        let mut rng = fastrand::Rng::with_seed(seed);
        let mut clock = Clock::default();
        let mut pad = None;
        let mut state = State::default();
        let mut effects = Vec::new();
        for mut record in records {
            clock
                .advance_to(record.integer()?)
                .map_err(|e| record.invalid(e))?;
            state.time_us = clock.now_us();
            state.revision += 1;
            let action = record.word()?;
            if action == "pad" {
                if pad.is_some() {
                    return Err(record.invalid("pad already present"));
                }
                let resolution = record.number()?;
                pad = Some(Trackpad::new(resolution).map_err(|e| record.invalid(e))?);
                state.resolution = Some(resolution);
                record.finish()?;
                continue;
            }
            let filter = pad
                .as_mut()
                .ok_or_else(|| record.invalid("no pad present"))?;
            match action {
                "remove" => {
                    pad = None;
                    state.resolution = None;
                }
                "resume" => filter.reset(),
                "recalibrate" => {
                    let resolution = record.number()?;
                    filter
                        .recalibrate(resolution)
                        .map_err(|e| record.invalid(e))?;
                    state.resolution = Some(resolution);
                }
                "motion" | "sample" => {
                    let raw = if action == "motion" {
                        (record.number()?, record.number()?)
                    } else {
                        let amplitude = record.number()?;
                        if amplitude <= 0.0 {
                            return Err(record.invalid("expected positive amplitude"));
                        }
                        let mut sample = || (2.0 * rng.f64() - 1.0) * amplitude;
                        (sample(), sample())
                    };
                    let delta = filter.motion(state.time_us, raw.0, raw.1);
                    state.position.0 += delta.0;
                    state.position.1 += delta.1;
                    if !state.position.0.is_finite() || !state.position.1.is_finite() {
                        return Err(record.invalid("non-finite pointer position"));
                    }
                    effects.push(Motion {
                        revision: state.revision,
                        time_us: state.time_us,
                        raw,
                        delta,
                    });
                }
                _ => return Err(record.invalid("unknown action")),
            }
            record.finish()?;
        }
        if effects.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "trace contains no motion",
            ));
        }
        Ok(Self {
            seed,
            state,
            effects,
        })
    }
}

struct Record<'a> {
    line: usize,
    fields: SplitAsciiWhitespace<'a>,
}

impl<'a> Record<'a> {
    fn invalid(&self, message: impl Display) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("line {}: {message}", self.line),
        )
    }

    fn word(&mut self) -> io::Result<&'a str> {
        self.fields
            .next()
            .ok_or_else(|| self.invalid("missing field"))
    }

    fn integer(&mut self) -> io::Result<u64> {
        self.word()?.parse().map_err(|e| self.invalid(e))
    }

    fn number(&mut self) -> io::Result<f64> {
        let value = self.word()?.parse::<f64>().map_err(|e| self.invalid(e))?;
        if !value.is_finite() {
            return Err(self.invalid("expected finite number"));
        }
        Ok(value)
    }

    fn finish(mut self) -> io::Result<()> {
        if self.fields.next().is_some() {
            return Err(self.invalid("unexpected extra field"));
        }
        Ok(())
    }
}
