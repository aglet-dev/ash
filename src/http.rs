//! Asks a server on this machine whether it is ready. Only as much of HTTP as
//! that takes.

use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::str::FromStr;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Longer than a server on this machine takes to accept a connection.
const CONNECT: Duration = Duration::from_millis(200);
/// Bytes in which the first line of an answer has to end.
const MAX_FIRST_LINE: usize = 8 * 1024;

/// An address such as `http://127.0.0.1:3000/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Url {
    /// `localhost` or an address, as it was given.
    host: String,
    pub port: u16,
    /// With what follows a `?`.
    path: String,
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "http://{}:{}{}", self.host, self.port, self.path)
    }
}

impl From<Url> for String {
    fn from(url: Url) -> Self {
        url.to_string()
    }
}

impl TryFrom<String> for Url {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl FromStr for Url {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let wrong = |problem: &str| {
            Err(format!(
                "{problem}; it takes an address on this machine, such as \
                 http://127.0.0.1:3000/health"
            ))
        };
        let Some(rest) = text.strip_prefix("http://") else {
            return wrong(match text.starts_with("https://") {
                true => "https is not supported",
                false => "the address has to start with http://",
            });
        };
        if text.contains(|c: char| c.is_whitespace() || c.is_control()) {
            return wrong("the address has a space");
        }
        let rest = rest.split('#').next().unwrap_or_default();
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (host, path) = rest.split_at(end);
        let port_at = host.rfind(':').filter(|at| !host[*at..].contains(']'));
        let (host, port) = match port_at {
            Some(at) => (&host[..at], host[at + 1..].parse().ok()),
            None => (host, Some(80)),
        };
        let Some(port) = port.filter(|port| *port > 0) else {
            return wrong("the port is no number up to 65535");
        };
        if !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
            return wrong("only localhost, 127.0.0.1 and [::1] can be asked");
        }
        let slash = if path.starts_with('/') { "" } else { "/" };
        Ok(Self {
            host: host.to_owned(),
            port,
            path: format!("{slash}{path}"),
        })
    }
}

impl Url {
    /// The status of the answer, or what the server does instead. Calls `accepted`
    /// once somebody listens. Takes no longer than until `deadline`, whatever the
    /// server does.
    pub fn ask(&self, deadline: Option<Instant>, accepted: impl FnOnce()) -> Result<u16, String> {
        let hosts: &[IpAddr] = match &*self.host {
            "127.0.0.1" => &LOCAL[..1],
            "[::1]" => &LOCAL[1..],
            _ => &LOCAL,
        };
        let mut connection = connect(hosts, self.port).ok_or("does not listen yet")?;
        accepted();
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: ash\r\nAccept: */*\r\n\
             Connection: close\r\n\r\n",
            self.path, self.host, self.port
        );
        let failed = |_| "has closed the connection without an answer".to_owned();
        let _ = connection.set_write_timeout(Some(CONNECT));
        connection.write_all(request.as_bytes()).map_err(failed)?;
        let mut answer = Vec::new();
        let mut buffer = [0; 1024];
        while !answer.contains(&b'\n') && answer.len() < MAX_FIRST_LINE {
            let left = deadline.map(|at| at.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return Err("has not answered".to_owned());
            }
            let _ = connection.set_read_timeout(left);
            match connection.read(&mut buffer) {
                Ok(0) => break,
                Ok(length) => answer.extend_from_slice(&buffer[..length]),
                Err(error) if is_over(&error) => {}
                Err(error) => return Err(failed(error)),
            }
        }
        status(&answer).ok_or_else(|| "does not answer with HTTP".to_owned())
    }
}

/// The addresses that `localhost` can stand for.
pub const LOCAL: [IpAddr; 2] = [
    IpAddr::V4(Ipv4Addr::LOCALHOST),
    IpAddr::V6(Ipv6Addr::LOCALHOST),
];

/// A connection to the first of these that accepts one.
pub fn connect(hosts: &[IpAddr], port: u16) -> Option<TcpStream> {
    let connect =
        |host: &IpAddr| TcpStream::connect_timeout(&SocketAddr::new(*host, port), CONNECT);
    hosts.iter().find_map(|host| connect(host).ok())
}

fn is_over(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;

    matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}

/// `HTTP/1.1 200 OK`
fn status(answer: &[u8]) -> Option<u16> {
    let line = answer.split(|byte| *byte == b'\n').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut words = line.split_ascii_whitespace();
    words.next()?.strip_prefix("HTTP/1.")?;
    words.next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_addresses_of_this_machine_are_taken() {
        for (given, expected) in [
            (
                "http://127.0.0.1:3000/health",
                "http://127.0.0.1:3000/health",
            ),
            ("http://localhost", "http://localhost:80/"),
            ("http://localhost:81?a=b#c", "http://localhost:81/?a=b"),
            ("http://[::1]:8080/a/b", "http://[::1]:8080/a/b"),
            ("http://[::1]", "http://[::1]:80/"),
        ] {
            assert_eq!(given.parse::<Url>().unwrap().to_string(), expected);
        }
        for given in [
            "https://localhost/",
            "localhost:3000",
            "http://example.com/",
            "http://127.0.0.1.example.com/",
            "http://localhost@example.com/",
            "http://user@localhost/",
            "http://10.0.0.1/",
            "http://localhost:0/",
            "http://localhost:99999/",
            "http://localhost:/",
            "http://localhost/a b",
            "http://localhost/\r\nX: y",
            "http://",
        ] {
            assert!(given.parse::<Url>().is_err(), "{given}");
        }
    }

    #[test]
    fn the_status_is_read_from_the_first_line() {
        for (answer, expected) in [
            ("HTTP/1.1 200 OK\r\n", Some(200)),
            ("HTTP/1.0 503\r\n", Some(503)),
            ("SSH-2.0-OpenSSH_9.6\r\n", None),
            ("", None),
        ] {
            assert_eq!(status(answer.as_bytes()), expected);
        }
    }
}
