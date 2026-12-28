//! The compositor owns sampling, clipping, blending order and target transfer.
//! Local WGSL sees just one already blurred, permitted working-light pixel.

mod privacy;

use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use naga::back::spv;
use naga::front::wgsl;
use naga::valid::{Capabilities, ValidationFlags, Validator};
use naga::{Expression, Statement, TypeInner};
pub use privacy::Privacy;
pub(crate) use privacy::redactions;

/// One animation snapshot. Reuse it for every destination in a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    /// Top left in physical output pixels before clipping.
    pub origin: [i32; 2],
    pub size: [u32; 2],

    /// Compositor animation clock in seconds, wrapping daily.
    pub seconds: f32,

    /// Normalized animation progress, inclusive of both endpoints.
    pub progress: f32,
}

impl Panel {
    /// Fragment push constants, including reference white in 100-nit units.
    pub(crate) fn constants(self, white: f32) -> Option<[f32; 8]> {
        if self.size.contains(&0)
            || !(0.0..=86_400.0).contains(&self.seconds)
            || !(0.0..=1.0).contains(&self.progress)
            || !(0.0 < white && white <= 100.0)
        {
            return None;
        }
        let [x, y] = self.origin;
        let [w, h] = self.size;
        Some([
            x as f32,
            y as f32,
            w as f32,
            h as f32,
            self.seconds,
            self.progress,
            white,
            0.0,
        ])
    }
}

const MAX_BYTES: usize = 16 * 1024;

/// Immutable SPIR-V candidate. Compile away from the frame loop and only
/// replace the active program after the new Vulkan pipeline is ready.
#[derive(Debug)]
pub struct Program(Vec<u32>);

impl Program {
    /// Compile the shipped animated panel with the same restrictions as a file.
    pub fn bundled() -> io::Result<Self> {
        Self::compile(include_str!("panel.wgsl"))
    }

    /// Read a regular UTF-8 file of at most 16 KiB. Supply one straight-line
    /// `fn effect(backdrop: vec4f, seconds: f32, progress: f32, white: f32) ->
    /// vec4f`. The input and return value are premultiplied linear BT.2020, 100
    /// nits per unit. Invalid hooks return `InvalidData` without changing live
    /// state.
    pub fn load(path: &Path) -> io::Result<Self> {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
            return Err(invalid("expected a regular WGSL file of at most 16 KiB"));
        }
        let mut source = String::with_capacity(meta.len() as usize);
        file.take(MAX_BYTES as u64 + 1)
            .read_to_string(&mut source)?;
        if source.len() > MAX_BYTES {
            return Err(invalid("WGSL file grew beyond 16 KiB"));
        }
        Self::compile(&source)
    }

    pub(crate) fn words(&self) -> &[u32] {
        &self.0
    }

    fn compile(hook: &str) -> io::Result<Self> {
        // Resolve the hook *alone* first. It cannot name the texture, push
        // constants or any resource introduced by the compositor wrapper.
        validate_hook(hook)?;
        let source = [hook, "\n", include_str!("fragment.wgsl")].concat();
        let module =
            wgsl::parse_str(&source).map_err(|err| invalid(err.emit_to_string(&source)))?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::IMMEDIATES)
            .validate(&module)
            .map_err(|err| invalid(err.emit_to_string(&source)))?;
        let words = spv::write_vec(&module, &info, &spv::Options::default(), None)
            .map_err(|err| invalid(err.to_string()))?;
        Ok(Self(words))
    }
}

fn validate_hook(source: &str) -> io::Result<()> {
    let module = wgsl::parse_str(source).map_err(|err| invalid(err.emit_to_string(source)))?;
    let Some((_, hook)) = module.functions.iter().next() else {
        return Err(invalid("missing effect function"));
    };
    if hook.name.as_deref() != Some("effect")
        || module.functions.len() != 1
        || !module.entry_points.is_empty()
        || !module.global_variables.is_empty()
        || !module.overrides.is_empty()
        || module
            .types
            .iter()
            .any(|(_, ty)| !matches!(ty.inner, TypeInner::Scalar(_) | TypeInner::Vector { .. }))
        || hook.expressions.len() > 256
        || hook
            .expressions
            .iter()
            .any(|(_, expr)| matches!(expr, Expression::Derivative { .. }))
        || hook
            .body
            .iter()
            .any(|stmt| !matches!(stmt, Statement::Emit(_) | Statement::Return { .. }))
    {
        return Err(invalid("expected one bounded, straight-line pixel effect"));
    }
    Validator::new(ValidationFlags::all(), Capabilities::empty())
        .validate(&module)
        .map_err(|err| invalid(err.emit_to_string(source)))?;
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests;
