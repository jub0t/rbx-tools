use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// Roblox returned 401. Any logged-in session fixes this; ownership is not
    /// consulted, so this is never about who owns the item.
    NeedsAuth(u64),
    /// Roblox returned 403. The session is valid but this asset is restricted;
    /// authenticating harder will not help.
    Forbidden(u64),
    NotFound(u64),
    Http(String),
    Decode(String),
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NeedsAuth(id) => write!(
                f,
                "asset {id} requires a logged-in session (you do not need to own it)"
            ),
            Error::Forbidden(id) => write!(
                f,
                "asset {id} is restricted: private or distribution-limited by its creator"
            ),
            Error::NotFound(id) => write!(f, "asset {id} does not exist"),
            Error::Http(m) => write!(f, "http error: {m}"),
            Error::Decode(m) => write!(f, "decode error: {m}"),
            Error::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
