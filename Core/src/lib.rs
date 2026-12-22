use anyhow::{bail, Context, Result};
use reqwest::{Client, Response};
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, LazyLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use url::Url;

mod backoff;
pub use backoff::LoginBackoff;

const CONNECTIVITY_URL: &str = "https://1.1.1.1/dns-query?name=example.com&type=A";
const DISCOVERY_URL: &str = "http://www.gstatic.com/generate_204";
const DNS_JSON: &str = "application/dns-json";
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const VERIFICATION_DELAYS_MS: [u64; 3] = [0, 250, 750];
const MAX_BODY: usize = 256 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub username: String,
    pub interval_seconds: u64,
    pub auto_connect: bool,
    pub start_at_login: bool,
    pub portal_url: String,
    pub discovered_portal_url: String,
    pub renewal_minutes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            username: String::new(),
            interval_seconds: 15,
            auto_connect: false,
            start_at_login: false,
            portal_url: String::new(),
            discovered_portal_url: String::new(),
            renewal_minutes: 30,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        if !(5..=3600).contains(&self.interval_seconds) {
            bail!("Check interval must be between 5 and 3600 seconds");
        }
        if self.username.len() > 256 {
            bail!("Account is too long");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Online,
    NeedsLogin,
    Unstable,
    Checking,
    Authenticating,
    Stopped,
    MissingCredentials,
    LoginFailed,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckResult {
    pub status: Status,
    pub discovered_portal_url: Option<String>,
}

#[derive(Clone)]
pub struct Engine {
    connectivity_client: Client,
    discovery_client: Client,
    portal_client: Client,
    connectivity_url: Url,
    discovery_url: Url,
    fallback_discovery_url: Option<Url>,
    portal: Option<Url>,
    discovered_portal: Option<Url>,
}

struct Page {
    url: Url,
    code: u16,
    body: String,
    location: Option<Url>,
}

struct LoginForm {
    page: Url,
    action: Url,
    magic: String,
    return_url: Option<String>,
}

enum Connection {
    Online,
    NeedsLogin(Box<LoginForm>),
}

impl Engine {
    pub fn new() -> Result<Self> {
        Self::with_portal("", "")
    }

    pub fn with_portal(portal: &str, discovered_portal: &str) -> Result<Self> {
        Self::with_endpoints(CONNECTIVITY_URL, DISCOVERY_URL, portal, discovered_portal)
    }

    pub fn with_endpoints(
        connectivity_url: &str,
        discovery_url: &str,
        portal: &str,
        discovered_portal: &str,
    ) -> Result<Self> {
        let connectivity_url = parse_http_url(connectivity_url)?;
        let discovery_url = parse_http_url(discovery_url)?;
        let portal = parse_portal_address(portal)?;
        let discovered_portal = parse_portal_address(discovered_portal)
            .ok()
            .flatten()
            .filter(|url| url.path() == "/");
        let connectivity_client = client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let cookies = Arc::new(reqwest::cookie::Jar::default());
        let discovery_client = client_builder()
            .cookie_provider(cookies.clone())
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    attempt.error("Too many redirects")
                } else if is_challenge(attempt.url()) || validate_http(attempt.url()).is_err() {
                    // Preserve the gateway address if the challenge itself fails.
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .build()?;
        let portal_client = client_builder()
            .cookie_provider(cookies)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    attempt.error("Too many redirects")
                } else if validate_http(attempt.url()).is_err()
                    || attempt
                        .previous()
                        .first()
                        .is_some_and(|url| url.origin() != attempt.url().origin())
                {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .build()?;
        Ok(Self {
            connectivity_client,
            discovery_client,
            portal_client,
            connectivity_url,
            discovery_url,
            fallback_discovery_url: None,
            portal,
            discovered_portal,
        })
    }

    /// Set a second source for discovering the campus gateway.
    pub fn with_fallback_discovery(mut self, url: &str) -> Result<Self> {
        self.fallback_discovery_url = Some(parse_http_url(url)?);
        Ok(self)
    }

    async fn page(mut response: Response) -> Result<Page> {
        let url = response.url().clone();
        let code = response.status().as_u16();
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| url.join(value.to_str().ok()?).ok());
            if location.is_some() {
                return Ok(Page {
                    url,
                    code,
                    body: String::new(),
                    location,
                });
            }
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len() + chunk.len() > MAX_BODY {
                bail!("Portal response is too large");
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Page {
            url,
            code,
            body: String::from_utf8_lossy(&bytes).into_owned(),
            location: None,
        })
    }

    async fn get_page(client: &Client, url: &Url) -> Result<Page> {
        Self::page(
            client
                .get(url.clone())
                .header("Cache-Control", "no-cache")
                .timeout(PROBE_TIMEOUT)
                .send()
                .await?,
        )
        .await
    }

    async fn is_online(&self) -> bool {
        let response = self
            .connectivity_client
            .get(self.connectivity_url.clone())
            .header(reqwest::header::ACCEPT, DNS_JSON)
            .timeout(PROBE_TIMEOUT)
            .send()
            .await;
        let Ok(response) = response else { return false };
        if response.status() != reqwest::StatusCode::OK
            || !response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    value
                        .split(';')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .eq_ignore_ascii_case(DNS_JSON)
                })
        {
            return false;
        }
        #[derive(Deserialize)]
        struct DnsReply {
            #[serde(rename = "Status")]
            status: u32,
        }
        Self::page(response).await.is_ok_and(|page| {
            serde_json::from_str::<DnsReply>(&page.body).is_ok_and(|reply| reply.status == 0)
        })
    }

    async fn find_login(&self, page: Page, pinned_origin: Option<&Url>) -> Result<LoginForm> {
        let permits_url = |url: &Url| {
            validate_http(url).is_ok()
                && pinned_origin.is_none_or(|portal| portal.origin() == url.origin())
        };
        let from_portal = is_challenge(&page.url) || pinned_origin.is_some();
        let successful = (200..300).contains(&page.code);
        if from_portal && successful && permits_url(&page.url) {
            if let Ok(form) = login_form(&page.url, &page.body) {
                return Ok(form);
            }
        }
        let is_portal_redirect =
            |url: &Url| is_challenge(url) && permits_url(url) && *url != page.url;
        let redirect = page
            .location
            .as_ref()
            .filter(|url| is_portal_redirect(url))
            .cloned()
            .or_else(|| script_redirect(&page.url, &page.body, is_portal_redirect))
            .context("No NCUT portal found")?;
        if let Ok(page) = Self::get_page(&self.portal_client, &redirect).await {
            if (200..300).contains(&page.code) {
                if let Ok(form) = login_form(&page.url, &page.body) {
                    return Ok(form);
                }
            }
        }
        let url = fresh_login_url(redirect);
        let page = Self::get_page(&self.portal_client, &url)
            .await
            .context("Could not refresh the discovered login page")?;
        anyhow::ensure!(
            (200..300).contains(&page.code),
            "Portal did not serve a login page"
        );
        login_form(&page.url, &page.body)
    }

    async fn direct_login(&self, portal: &Url) -> Result<LoginForm> {
        let url = if matches!(portal.path(), "/" | "/login") {
            fresh_login_url(portal.clone())
        } else {
            portal.clone()
        };
        let page = Self::get_page(&self.portal_client, &url)
            .await
            .context("Configured portal is unavailable")?;
        self.find_login(page, Some(portal)).await
    }

    async fn discover_form(&self, discovery_url: &Url) -> Result<LoginForm> {
        let page = Self::get_page(&self.discovery_client, discovery_url).await?;
        self.find_login(page, self.portal.as_ref()).await
    }

    async fn discover(&self) -> Result<(Connection, Option<String>)> {
        if self.is_online().await {
            return Ok((Connection::Online, None));
        }
        if let Some(portal) = self.portal.as_ref().or(self.discovered_portal.as_ref()) {
            if let Ok(form) = self.direct_login(portal).await {
                return Ok((Connection::NeedsLogin(Box::new(form)), None));
            }
        }
        let mut found = self.discover_form(&self.discovery_url).await;
        if found.is_err() {
            if let Some(url) = &self.fallback_discovery_url {
                found = self.discover_form(url).await;
            }
        }
        let form = found?;
        let discovered = (self.portal.is_none()
            && self
                .discovered_portal
                .as_ref()
                .is_none_or(|portal| portal.origin() != form.page.origin()))
        .then(|| format!("{}/", form.page.origin().ascii_serialization()));
        Ok((Connection::NeedsLogin(Box::new(form)), discovered))
    }

    pub async fn check(&self) -> CheckResult {
        self.run_check(|| None, false).await
    }

    /// Check and submit the same challenge, only loading credentials if the portal needs them.
    pub async fn reconnect(
        &self,
        credentials: impl FnOnce() -> Option<(String, String)>,
    ) -> CheckResult {
        self.run_check(credentials, true).await
    }

    /// Reconnect from a recurring check. While a rejected login waits for its next
    /// attempt, only look for recovery and keep reporting the failure.
    pub async fn monitor(
        &self,
        backoff: &mut LoginBackoff,
        credentials: impl FnOnce() -> Option<(String, String)>,
    ) -> CheckResult {
        let waiting = backoff.is_waiting(Instant::now());
        let mut result = if waiting {
            self.check().await
        } else {
            self.reconnect(credentials).await
        };
        if waiting && result.status == Status::NeedsLogin {
            result.status = Status::LoginFailed;
        } else {
            backoff.record(result.status, Instant::now());
        }
        result
    }

    async fn run_check(
        &self,
        credentials: impl FnOnce() -> Option<(String, String)>,
        login: bool,
    ) -> CheckResult {
        let Ok((connection, discovered_portal_url)) = self.discover().await else {
            return CheckResult {
                status: Status::Unstable,
                discovered_portal_url: None,
            };
        };
        let status = match connection {
            Connection::Online => Status::Online,
            Connection::NeedsLogin(form) if login => match credentials() {
                Some((username, password)) => self
                    .submit(*form, &username, &password)
                    .await
                    .unwrap_or(Status::LoginFailed),
                None => Status::MissingCredentials,
            },
            Connection::NeedsLogin(_) => Status::NeedsLogin,
        };
        CheckResult {
            status,
            discovered_portal_url,
        }
    }

    pub async fn connect(&self, username: &str, password: &str) -> Result<Status> {
        if username.trim().is_empty() || password.is_empty() {
            return Ok(Status::MissingCredentials);
        }
        match self.discover().await?.0 {
            Connection::Online => Ok(Status::Online),
            Connection::NeedsLogin(form) => self.submit(*form, username, password).await,
        }
    }

    /// Ask a configured gateway to renew the session, even while the probe is online.
    pub async fn renew(&self, credentials: impl FnOnce() -> Option<(String, String)>) -> bool {
        let Some(portal) = &self.portal else {
            return false;
        };
        let Ok(form) = self.direct_login(portal).await else {
            return false;
        };
        let Some((username, password)) = credentials() else {
            return false;
        };
        if username.trim().is_empty() || password.is_empty() {
            return false;
        }
        self.authenticate(form, &username, &password)
            .await
            .unwrap_or(false)
    }

    async fn submit(&self, form: LoginForm, username: &str, password: &str) -> Result<Status> {
        if username.trim().is_empty() || password.is_empty() {
            return Ok(Status::MissingCredentials);
        }
        // The gateway can finish authentication even if the POST response is lost.
        let _ = self.authenticate(form, username, password).await;
        for delay in VERIFICATION_DELAYS_MS {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            if self.is_online().await {
                return Ok(Status::Online);
            }
        }
        Ok(Status::LoginFailed)
    }

    async fn authenticate(&self, form: LoginForm, username: &str, password: &str) -> Result<bool> {
        let response = self
            .portal_client
            .post(form.action)
            .header("Origin", form.page.origin().ascii_serialization())
            .header("Referer", form.page.as_str())
            .form(&[
                (
                    "4Tredir",
                    form.return_url
                        .as_deref()
                        .unwrap_or(self.connectivity_url.as_str()),
                ),
                ("magic", form.magic.as_str()),
                ("username", username),
                ("password", password),
            ])
            .send()
            .await?;
        let mut page = Self::page(response).await?;
        if let Some(keepalive) = script_redirect(&page.url, &page.body, |url| {
            url.path() == "/keepalive"
                && url.query().is_some_and(|query| !query.is_empty())
                && url.origin() == page.url.origin()
                && validate_http(url).is_ok()
                && *url != page.url
        }) {
            page = Self::get_page(&self.portal_client, &keepalive).await?;
        }
        Ok((200..300).contains(&page.code)
            && page.url.path() == "/keepalive"
            && page.body.contains("/logout?"))
    }
}

fn client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(4))
        .user_agent(concat!("NCUT-Auto-Login/", env!("CARGO_PKG_VERSION")))
}

pub fn parse_portal_address(address: &str) -> Result<Option<Url>> {
    if address.trim().is_empty() {
        return Ok(None);
    }
    let url = parse_http_url(address.trim())?;
    anyhow::ensure!(
        url.query().is_none() && url.fragment().is_none(),
        "Use a portal address without a query or fragment"
    );
    Ok(Some(url))
}

fn parse_http_url(address: &str) -> Result<Url> {
    let url = Url::parse(address)?;
    validate_http(&url)?;
    Ok(url)
}

fn validate_http(url: &Url) -> Result<()> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("Invalid portal URL");
    }
    Ok(())
}

fn fresh_login_url(mut portal: Url) -> Url {
    // The request uses an opaque query. The form supplies its own challenge.
    let marker = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    portal.set_path("/login");
    portal.set_query(Some(&format!("{marker:016x}")));
    portal.set_fragment(None);
    portal
}

fn is_challenge(url: &Url) -> bool {
    matches!(url.path(), "/fgtauth" | "/login")
        && url.query().is_some_and(|query| !query.is_empty())
}

fn script_redirect(base: &Url, body: &str, matches: impl FnMut(&Url) -> bool) -> Option<Url> {
    static PATTERN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"\blocation\s*(?:(?:\.href)?\s*=|\.(?:replace|assign)\s*\()\s*["']([^"']+)["']"#,
        )
        .expect("Fortinet redirect pattern")
    });
    PATTERN
        .captures_iter(body)
        .filter_map(|capture| base.join(&capture[1].replace("&amp;", "&")).ok())
        .find(matches)
}

fn login_form(base: &Url, body: &str) -> Result<LoginForm> {
    let html = Html::parse_document(body);
    let title = Selector::parse("title").unwrap();
    let title = html
        .select(&title)
        .next()
        .map(|e| e.text().collect::<String>())
        .unwrap_or_default();
    if !title.contains("勤益科技大學") {
        bail!("Portal is not an NCUT login page");
    }
    let forms = Selector::parse("form").unwrap();
    let inputs = Selector::parse("input").unwrap();
    for form in html.select(&forms) {
        let fields: Vec<_> = form.select(&inputs).collect();
        if !["username", "password"]
            .iter()
            .all(|name| fields.iter().any(|e| e.value().attr("name") == Some(name)))
        {
            continue;
        }
        let input_value = |name| {
            fields
                .iter()
                .find(|e| e.value().attr("name") == Some(name))
                .and_then(|e| e.value().attr("value"))
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let magic = input_value("magic")
            .or_else(|| {
                (base.path() == "/fgtauth").then_some(())?;
                let token = base.query()?.split('&').next()?;
                (!token.contains('=')).then(|| token.to_owned())
            })
            .filter(|s| !s.is_empty())
            .context("Portal token is missing")?;
        let target = base.join(
            form.value()
                .attr("action")
                .filter(|s| !s.is_empty())
                .unwrap_or("/"),
        )?;
        validate_http(&target)?;
        if target.origin() != base.origin() {
            bail!("Login form changed origin");
        }
        return Ok(LoginForm {
            page: base.clone(),
            action: target,
            magic,
            return_url: input_value("4Tredir"),
        });
    }
    bail!("NCUT login form is missing")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redirects_and_form_origin() {
        let base = Url::parse("http://192.168.1.1:1000/").unwrap();
        let url =
            script_redirect(&base, "window.location.href='/fgtauth?abc';", is_challenge).unwrap();
        assert_eq!(url.as_str(), "http://192.168.1.1:1000/fgtauth?abc");
        let body = "<title>勤益科技大學</title><form action='/auth'><input name='username'><input name='password'><input name='magic' value='a&amp;b'></form>";
        let form = login_form(&url, body).unwrap();
        assert_eq!(form.action.as_str(), "http://192.168.1.1:1000/auth");
        assert_eq!(form.magic, "a&b");
        assert!(login_form(&url, &body.replace("/auth", "https://example.com/")).is_err());
        assert!(
            validate_http(&Url::parse("http://user:pass@example.com/fgtauth?a").unwrap()).is_err()
        );
        let direct = base.join("/login?magic=").unwrap();
        let missing_magic = "<title>勤益科技大學</title><form action='/'>
            <input name='username'><input name='password'></form>";
        assert!(login_form(&direct, missing_magic).is_err());
    }
}
