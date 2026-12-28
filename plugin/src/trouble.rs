use std::fmt;
use std::time::Duration;

use kasa_core::Error;

const ACCOUNT_HOLD: Duration = Duration::from_secs(30 * 60);
const SHORT_HOLD: Duration = Duration::from_secs(15 * 60);

const FORBIDDEN: &str = "returned status 403";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Trouble {
    WrongAccount,
    NoAccount,
    LoginRefused,
    LoginFailed,
    LoginCut,
    NotStored,
    Closed,
    OtherLogin,
    TooManyFailures,
    OtherPlugin,
    Unsupported(String),
    SessionEnded,
    Refused(i64),
    Unreachable,
    Damaged,
}

impl Trouble {
    pub fn hold(&self) -> Option<Duration> {
        match self {
            Trouble::WrongAccount => Some(ACCOUNT_HOLD),
            Trouble::NoAccount
            | Trouble::LoginRefused
            | Trouble::LoginFailed
            | Trouble::LoginCut
            | Trouble::OtherLogin
            | Trouble::OtherPlugin
            | Trouble::Unsupported(_) => Some(SHORT_HOLD),
            _ => None,
        }
    }
}

const CODES: [(&str, Trouble); 4] = [
    ("account", Trouble::WrongAccount),
    ("refused", Trouble::LoginRefused),
    ("failed", Trouble::LoginFailed),
    ("cut", Trouble::LoginCut),
];

impl Trouble {
    pub fn code(&self) -> Option<&'static str> {
        CODES.iter().find(|(_, trouble)| trouble == self).map(|(code, _)| *code)
    }

    pub fn unless_more_than(most: usize, count: usize) -> Result<(), Trouble> {
        if count <= most {
            return Ok(());
        }
        Err(Trouble::Unsupported(format!("it names more than {most} sockets or devices behind it, which no such device has")))
    }

    pub fn is_a_failed_proof(&self) -> bool {
        matches!(self, Trouble::WrongAccount | Trouble::LoginFailed)
    }

    pub fn from_code(code: &str) -> Option<Trouble> {
        CODES.iter().find(|(known, _)| *known == code).map(|(_, trouble)| trouble.clone())
    }
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Trouble::WrongAccount => {
                "it rejected the TP-Link account; check the e-mail and the password, in which upper and lower case count"
            }
            Trouble::NoAccount => {
                "it asks for a login; enter the e-mail and the password of the TP-Link account it was set up with"
            }
            Trouble::LoginRefused => {
                "it refused the login; for a Kasa device, turn Third-Party Compatibility on in the Kasa or Tapo app (Me, Third-Party Services), or off and on again; for a Tapo device, use the plugin TP-Link Tapo"
            }
            Trouble::LoginFailed => {
                "the login did not succeed; it is asked again in a quarter of an hour, so that it does not lock itself"
            }
            Trouble::OtherLogin => {
                "it does not offer a login that this plugin uses; turn Third-Party Compatibility on in the Kasa or Tapo app (Me, Third-Party Services) and update its firmware"
            }
            Trouble::OtherPlugin => "it is a Tapo device; use the plugin TP-Link Tapo for it",
            Trouble::LoginCut => "the connection broke during the login; it is asked again in a while, so that it does not lock itself",
            Trouble::NotStored => "it waits, because the storage of Reeve, which has to note each login, cannot be written",
            Trouble::Closed => "it waits, because what the plugin noted about failed logins is damaged",
            Trouble::TooManyFailures => "it waits, because too many logins failed within the last half hour",
            Trouble::Unsupported(reason) => reason,
            Trouble::SessionEnded => "it ended the session",
            Trouble::Refused(code) => return write!(f, "it refused the request with the code {code}"),
            Trouble::Unreachable => "it does not answer",
            Trouble::Damaged => "its answer cannot be read",
        })
    }
}

impl Trouble {
    pub fn of_login(error: Error) -> Trouble {
        match error {
            Error::AuthenticationFailed(_) => Trouble::WrongAccount,
            Error::Protocol(reason) if reason.contains(FORBIDDEN) => Trouble::LoginRefused,
            other => Trouble::of_request(other),
        }
    }

    pub fn of_request(error: Error) -> Trouble {
        match error {
            Error::Protocol(reason) if reason.contains(FORBIDDEN) => Trouble::SessionEnded,
            Error::ConnectionFailed(_) | Error::Timeout(_) | Error::IoError(_) => Trouble::Unreachable,
            _ => Trouble::Damaged,
        }
    }
}
