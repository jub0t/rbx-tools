use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// File does not begin with `version `.
    BadMagic,
    /// Well-formed version line naming a version we cannot read.
    UnsupportedVersion(String),
    /// A buffer declared in the header runs past the end of the file.
    Truncated {
        what: &'static str,
        need: usize,
        have: usize,
    },
    Malformed(String),
    /// v7 geometry is Draco-compressed and the `draco` feature is off.
    DracoUnavailable,
    DracoDecode(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadMagic => write!(f, "not a Roblox mesh: missing `version ` magic"),
            Error::UnsupportedVersion(v) => write!(f, "unsupported mesh version {v}"),
            Error::Truncated { what, need, have } => {
                write!(f, "{what} needs {need} bytes but the file has {have}")
            }
            Error::Malformed(m) => write!(f, "malformed mesh: {m}"),
            Error::DracoUnavailable => write!(
                f,
                "mesh v7 geometry is Draco-compressed; rebuild rbx-mesh with the `draco` feature"
            ),
            Error::DracoDecode(m) => write!(f, "draco decode failed: {m}"),
        }
    }
}

impl std::error::Error for Error {}
