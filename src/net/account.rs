//! Account-wide calls. Sent directly only, never through a browser window.

use serde::Deserialize;

use super::*;

/// A place signed in to the account.
#[derive(Deserialize)]
pub struct Device {
    #[serde(default)]
    pub is_current: bool,
    #[serde(default)]
    pub client_platform: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub os: String,
    /// Seconds since 1970.
    #[serde(default)]
    pub created_at: f64,
}

#[derive(Deserialize)]
struct Devices {
    auth_tokens: Vec<Device>,
}

#[derive(Deserialize)]
struct Settings {
    training_allowed: bool,
}

/// The last data export asked for on the website.
#[derive(Deserialize)]
pub struct Export {
    pub status: Option<String>,
    /// Anyone with this link can download the chats. Never print or log it.
    pub history_download_url: Option<String>,
}

impl Client {
    pub fn devices(&self) -> Result<Vec<Device>, Error> {
        let ep = endpoints::DEVICES;
        let got: Devices = self.request(ep, Payload::Get, &[], |r| unwrap(ep, r))?;
        Ok(got.auth_tokens)
    }

    /// Whether DeepSeek may train on the chats.
    pub fn training(&self) -> Result<bool, Error> {
        let ep = endpoints::SETTINGS;
        let got: Settings = self.request(ep, Payload::Get, &[], |r| unwrap(ep, r))?;
        Ok(got.training_allowed)
    }

    pub fn set_training(&self, allowed: bool) -> Result<(), Error> {
        let body = json!({ "training_allowed": allowed });
        self.done(endpoints::UPDATE_SETTINGS, &body)
    }

    pub fn export(&self) -> Result<Export, Error> {
        let ep = endpoints::EXPORT;
        self.request(ep, Payload::Get, &[], |r| unwrap(ep, r))
    }

    /// Fetches an export from its storage host, without the login token.
    pub fn download(&self, url: &str, to: &mut impl std::io::Write) -> Result<(), Error> {
        let ep = endpoints::EXPORT;
        // fixed messages: a transport error can quote the link
        let failed = |message: &str| Error::Network {
            endpoint: ep,
            message: message.into(),
        };
        if !url.starts_with("https://") {
            return Err(failed("the download link is not https"));
        }
        let response = self
            .agent
            .get(url)
            .call()
            .map_err(|_| failed("the download could not start"))?;
        check_status(ep, &response)?;
        std::io::copy(&mut response.into_body().into_reader(), to)
            .map_err(|_| failed("the download stopped early"))?;
        Ok(())
    }

    pub fn delete_all(&self) -> Result<(), Error> {
        self.yes(endpoints::DELETE_ALL)
    }

    /// Ends every session, this login's included.
    pub fn logout_all(&self) -> Result<(), Error> {
        self.yes(endpoints::LOGOUT_ALL)
    }

    /// A call with no body that only says yes.
    fn yes(&self, ep: &'static str) -> Result<(), Error> {
        let empty = Payload::Bytes("application/json", b"");
        self.request(ep, empty, &[], |r| unwrap::<Value>(ep, r))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_account_replies() {
        let devices: Devices = serde_json::from_str(
            r#"{"auth_tokens":[{"token_id":"x","is_current":true,"label":null,
                "client_platform":"web","device_name":"Firefox","os":"Linux","created_at":1.5}]}"#,
        )
        .unwrap();
        assert!(devices.auth_tokens[0].is_current);
        let export: Export = serde_json::from_str(
            r#"{"status":"FINISHED","history_download_url":"https://x","expires_at":2}"#,
        )
        .unwrap();
        assert_eq!(export.status.as_deref(), Some("FINISHED"));
    }
}
