//! The S4 ProfileManagement "get" operation is a POST that starts a job.
//! GET of the stored snapshot is the only profile read used here.
use std::io::{self, BufRead, Read};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use ureq::http::{uri::Authority, HeaderValue};
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use ureq::Agent;

use super::{read_file, Request, LIMIT};
use crate::cli::FujitsuProfileOptions;

const BASE: &str = "/rest/v1/Oem/eLCM/ProfileManagement";

pub(super) struct Client {
    agent: Agent,
    origin: String,
    auth: HeaderValue,
}

fn origin(host: &str) -> Result<String, String> {
    let invalid = "expected an iRMC hostname or address with an optional HTTPS port";
    let host = host.strip_prefix("https://").unwrap_or(host);
    let authority = host.parse::<Authority>().map_err(|_| invalid)?;
    let name = authority.host();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
    {
        return Err(invalid.into());
    }
    if host != name {
        let port = host
            .strip_prefix(name)
            .and_then(|s| s.strip_prefix(':'))
            .ok_or(invalid)?;
        if port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || !matches!(port.parse::<u16>(), Ok(1..))
        {
            return Err(invalid.into());
        }
    }
    Ok(format!("https://{host}"))
}

fn credentials(user: &str, password: &str) -> Result<HeaderValue, String> {
    if user.is_empty()
        || user.contains(':')
        || password.is_empty()
        || user.chars().chain(password.chars()).any(char::is_control)
    {
        return Err("invalid or empty iRMC username or password".into());
    }
    let encoded = STANDARD.encode(format!("{user}:{password}"));
    let mut h =
        HeaderValue::from_str(&format!("Basic {encoded}")).map_err(|_| "invalid credentials")?;
    h.set_sensitive(true);
    Ok(h)
}

impl Client {
    pub(super) fn new(
        host: &str,
        opts: &FujitsuProfileOptions,
        timeout: Duration,
    ) -> Result<Self, String> {
        let origin = origin(host)?;
        let user = opts.user.as_deref().ok_or("missing --user")?;
        let mut tls = TlsConfig::builder();
        if let Some(path) = &opts.ca_cert {
            let pem = read_file(path)?;
            let cert = Certificate::from_pem(&pem).map_err(|_| "invalid PEM CA certificate")?;
            tls = tls.root_certs(RootCerts::Specific(vec![cert].into()));
        }
        let agent: Agent = Agent::config_builder()
            .tls_config(tls.build())
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build()
            .into();
        println!("iRMC profile service at {origin}");
        let password = if opts.password_stdin {
            let mut value = String::new();
            io::stdin()
                .lock()
                .take(4097)
                .read_line(&mut value)
                .map_err(|_| "cannot read iRMC password")?;
            if value.len() > 4096 {
                return Err("iRMC password input too long".into());
            }
            value.trim_end_matches(['\r', '\n']).to_owned()
        } else {
            rpassword::prompt_password("iRMC HTTPS password: ")
                .map_err(|_| "cannot prompt for iRMC password. Use --password-stdin for a pipe.")?
        };
        Ok(Self {
            agent,
            origin,
            auth: credentials(user, &password)?,
        })
    }

    pub(super) fn send(&self, request: Request<'_>) -> Result<Vec<u8>, String> {
        let url = format!("{}{}", self.origin, request.path());
        let (response, expected) = match request {
            Request::Set { payload, .. } => (
                self.agent
                    .post(url)
                    .header("Authorization", self.auth.clone())
                    .header("Accept", "application/json")
                    .header("Content-Type", "application/json")
                    .send(payload.to_string().as_str()),
                202,
            ),
            _ => (
                self.agent
                    .get(url)
                    .header("Authorization", self.auth.clone())
                    .header("Accept", "application/json")
                    .call(),
                200,
            ),
        };
        let mut response = response.map_err(|e| format!("iRMC HTTPS request failed: {e}"))?;
        let code = response.status().as_u16();
        if code != expected {
            let reason = match (code, request) {
                (404, Request::Stored) => "no SystemConfig snapshot. Obtain a fresh Server/SystemConfig JSON profile in eLCM first",
                (401 | 403, _) => "check the iRMC account and privileges",
                (409, _) => "another operation may be running",
                (503, _) => "check eLCM licensing, storage and active jobs",
                _ => "unexpected response",
            };
            return Err(format!("iRMC returned HTTP {code} ({reason})"));
        }
        if matches!(request, Request::Version)
            && !response
                .headers()
                .get("Server")
                .and_then(|s| s.to_str().ok())
                .is_some_and(|s| s.eq_ignore_ascii_case("iRMC S4 Webserver"))
        {
            return Err("could not verify iRMC S4 from the profile service".into());
        }
        response
            .body_mut()
            .with_config()
            .limit(LIMIT)
            .read_to_vec()
            .map_err(|e| format!("cannot read iRMC response: {e}"))
    }
}

impl Request<'_> {
    pub(super) fn path(&self) -> String {
        match self {
            Self::Stored => format!("{BASE}/SystemConfig"),
            Self::Version => format!("{BASE}/version"),
            Self::Set { bios: true, .. } => format!("{BASE}/set?inhibit_reboot"),
            Self::Set { bios: false, .. } => format!("{BASE}/set"),
            Self::Status(id) => format!("/sessionInformation/{id}/status"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_an_https_origin_with_no_embedded_credentials_or_paths() {
        for name in ["irmc.example.org", "192.0.2.12:8443", "[2001:db8::1]:443"] {
            let full = format!("https://{name}");
            assert_eq!(origin(name).unwrap(), full);
            assert_eq!(origin(&full).unwrap(), full);
        }
        for bad in [
            "",
            "http://host",
            "host:0",
            "host:",
            "host:84430",
            "host:abc",
            "user:fixture@host",
            "user@host",
            "host/path",
            "host?query",
            "host#fragment",
            "https://user@host:443",
            "host\nx",
        ] {
            assert!(!origin(bad).unwrap_err().contains("fixture"));
        }
    }

    #[test]
    fn password_is_confined_to_the_sensitive_authorization_header() {
        let header = credentials("user", "pass:word").unwrap();
        assert!(header.is_sensitive());
        assert_eq!(header.to_str().unwrap(), "Basic dXNlcjpwYXNzOndvcmQ=");
        assert!(credentials("u:admin", "example").is_err());
        assert!(credentials("u", "ex\nample").is_err());
        assert!(credentials("u", "").is_err());
    }
}
