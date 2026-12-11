use crate::{
    failure::{Cause, Failure, Scope, Stage},
    state::{Expect, HttpVersion, Identity, Probe, TlsVersion, https_url, subscription_url},
};
use chrono::{Datelike, FixedOffset, Utc};
use reqwest::{Client, ClientBuilder, Response, StatusCode, header};
use std::{
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};
use url::Url;

const HTTP_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_SUBSCRIPTION: usize = 32 * 1024 * 1024;
const MAX_PROBE: usize = 16 * 1024;

pub(crate) type Gateway = (SocketAddr, tokio_util::sync::CancellationToken);

pub(crate) async fn bound<T>(
    gateway: Option<Gateway>,
    fetch: impl AsyncFnOnce(Option<SocketAddr>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    if let Some((address, lifetime)) = gateway {
        tokio::select! {
            biased;
            _ = lifetime.cancelled() => Err(Failure::interrupted()),
            result = fetch(Some(address)) => result,
        }
    } else {
        fetch(None).await
    }
}

pub fn happ_day() -> u32 {
    Utc::now()
        .with_timezone(&FixedOffset::east_opt(10_800).expect("valid UTC offset"))
        .day()
}

pub fn client(gateway: Option<SocketAddr>, identity: Option<&Identity>) -> Result<Client, Failure> {
    let mut builder = client_builder(gateway)?.connect_timeout(HTTP_TIMEOUT);
    if let Some(identity) = identity {
        builder = builder.user_agent(identity.user_agent(happ_day()));
        builder = match identity.http {
            HttpVersion::Auto => builder,
            HttpVersion::Http1 => builder.http1_only(),
            HttpVersion::Http2 => builder.http2_prior_knowledge(),
        };
        let version = match identity.tls {
            TlsVersion::Auto => None,
            TlsVersion::Tls12 => Some(reqwest::tls::Version::TLS_1_2),
            TlsVersion::Tls13 => Some(reqwest::tls::Version::TLS_1_3),
        };
        if let Some(version) = version {
            builder = builder.min_tls_version(version).max_tls_version(version);
        }
    }
    builder.build().map_err(|_| client_setup_failure())
}

pub fn speedtest_client(gateway: SocketAddr) -> Result<Client, Failure> {
    client_builder(Some(gateway))?
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .build()
        .map_err(|_| client_setup_failure())
}

fn client_builder(gateway: Option<SocketAddr>) -> Result<ClientBuilder, Failure> {
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0);
    if let Some(gateway) = gateway {
        let proxy = reqwest::Proxy::all(format!("socks5h://{gateway}"))
            .map_err(|_| client_setup_failure())?;
        builder = builder.proxy(proxy);
    }
    Ok(builder)
}

fn client_setup_failure() -> Failure {
    Failure::new(
        Scope::Client,
        Stage::Setup,
        Cause::InvalidInput,
        "could not configure the HTTP client",
    )
}

pub async fn headers(
    request: reqwest::RequestBuilder,
    budget: Duration,
    scope: Scope,
) -> Result<(Response, Duration), Failure> {
    tokio::time::timeout(budget, send_headers(request, scope))
        .await
        .map_err(|_| timeout(scope, Stage::GetHeaders))?
}

pub(crate) async fn send_headers(
    request: reqwest::RequestBuilder,
    scope: Scope,
) -> Result<(Response, Duration), Failure> {
    let start = Instant::now();
    let response = request.send().await.map_err(|error| {
        if error.is_timeout() {
            timeout(scope, Stage::GetHeaders)
        } else {
            Failure::new(
                scope,
                Stage::GetHeaders,
                Cause::RequestFailed,
                "GET did not return HTTP headers",
            )
        }
    })?;
    Ok((response, start.elapsed()))
}

fn timeout(scope: Scope, stage: Stage) -> Failure {
    Failure::new(scope, stage, Cause::Timeout, "GET deadline expired")
}

pub fn check_status(status: StatusCode, scope: Scope) -> Result<(), Failure> {
    if status.is_success() {
        return Ok(());
    }
    Err(Failure::new(
        scope,
        Stage::Validation,
        Cause::HttpStatus,
        format!("GET returned HTTP {}", status.as_u16()),
    ))
}

pub async fn bytes(
    mut response: Response,
    max: usize,
    budget: Duration,
    scope: Scope,
) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    tokio::time::timeout(budget, async {
        while let Some(chunk) = response.chunk().await.map_err(|_| body_failure(scope))? {
            if chunk.len() > max - bytes.len() {
                return Err(Failure::new(
                    scope,
                    Stage::GetBody,
                    Cause::InvalidResponse,
                    "GET body exceeded the size limit",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| timeout(scope, Stage::GetBody))?
}

pub fn body_failure(scope: Scope) -> Failure {
    Failure::new(
        scope,
        Stage::GetBody,
        Cause::InvalidResponse,
        "GET body was interrupted or truncated",
    )
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Verified {
    pub service: usize,
    pub ip: Option<IpAddr>,
    pub headers_us: Option<u64>,
}

pub fn micros(duration: Duration) -> u64 {
    duration.as_micros().try_into().unwrap_or(u64::MAX)
}

pub async fn verify(gateway: SocketAddr, probes: &[Probe]) -> Result<Verified, Failure> {
    let client = client(Some(gateway), None)?;
    let mut last = Failure::new(
        Scope::Client,
        Stage::Setup,
        Cause::InvalidInput,
        "no verification service configured",
    );
    for (index, probe) in probes.iter().enumerate() {
        match verify_one(&client, probe, index).await {
            Ok(valid) => return Ok(valid),
            Err(error) => last = error,
        }
    }
    Err(last)
}

async fn verify_one(client: &Client, probe: &Probe, index: usize) -> Result<Verified, Failure> {
    let url = https_url(&probe.url).map_err(|_| {
        Failure::new(
            Scope::Client,
            Stage::Setup,
            Cause::InvalidInput,
            "invalid verification URL",
        )
    })?;
    let (response, elapsed) = headers(client.get(url), HTTP_TIMEOUT, Scope::Profile).await?;
    if response.status() == StatusCode::SERVICE_UNAVAILABLE {
        return Err(Failure::new(
            Scope::Service,
            Stage::Validation,
            Cause::HttpStatus,
            "the HTTPS verification endpoint reported HTTP 503",
        ));
    }
    check_status(response.status(), Scope::Profile)?;
    let body = bytes(response, MAX_PROBE, HTTP_TIMEOUT, Scope::Profile).await?;
    let ip = expecting(&probe.expect, &body).ok_or_else(|| {
        Failure::new(
            Scope::Profile,
            Stage::Validation,
            Cause::InvalidResponse,
            "GET response did not match the service expectation",
        )
    })?;
    Ok(Verified {
        service: index,
        ip,
        headers_us: Some(micros(elapsed)),
    })
}

fn expecting(expect: &Expect, body: &[u8]) -> Option<Option<IpAddr>> {
    let text = std::str::from_utf8(body).ok()?.trim();
    match expect {
        Expect::Ip => Some(Some(text.parse().ok()?)),
        Expect::JsonIp(field) => {
            let json: serde_json::Value = serde_json::from_slice(body).ok()?;
            Some(Some(json.get(field)?.as_str()?.parse().ok()?))
        }
        Expect::ExactBody(expected) if text == expected => Some(None),
        Expect::ExactBody(_) => None,
    }
}

pub struct Subscription {
    pub bytes: Vec<u8>,
    pub interval: Option<u64>,
}

pub(crate) async fn download(
    client: &Client,
    target: Url,
    limit: usize,
) -> Result<Vec<u8>, Failure> {
    let response = get_following(
        target,
        |url| client.get(url.clone()),
        || {
            Failure::new(
                Scope::Operation,
                Stage::Validation,
                Cause::InvalidResponse,
                "invalid download redirect",
            )
        },
    )
    .await?;
    bytes(response, limit, HTTP_TIMEOUT, Scope::Operation).await
}

pub async fn subscription(
    url: &str,
    gateway: Option<SocketAddr>,
    identity: &Identity,
) -> Result<Subscription, Failure> {
    let invalid = || {
        Failure::new(
            Scope::Operation,
            Stage::Setup,
            Cause::InvalidInput,
            "invalid subscription URL or redirect",
        )
    };
    let scope = Scope::Operation;
    let client = client(gateway, Some(identity))?;
    let mut target = subscription_url(url).map_err(|_| invalid())?;
    let origin = target.origin();
    let decode = |value: &str| {
        percent_encoding::percent_decode_str(value)
            .decode_utf8()
            .map(|value| value.into_owned())
            .map_err(|_| invalid())
    };
    let auth = if !target.username().is_empty() || target.password().is_some() {
        let auth = (
            decode(target.username())?,
            target.password().map(decode).transpose()?,
        );
        target.set_username("").map_err(|_| invalid())?;
        target.set_password(None).map_err(|_| invalid())?;
        Some(auth)
    } else {
        None
    };
    let response = get_following(
        target,
        |target| {
            let mut request = client.get(target.clone());
            if target.origin() == origin
                && let Some((username, password)) = &auth
            {
                request = request.basic_auth(username, password.as_deref());
            }
            if identity.device_headers && target.origin() == origin {
                for (key, value) in [
                    ("x-hwid", &identity.hwid),
                    ("x-device-model", &identity.model),
                    ("x-device-os", &identity.os),
                    ("x-ver-os", &identity.os_version),
                ] {
                    request = request.header(key, value);
                }
            }
            request
        },
        invalid,
    )
    .await?;
    let interval = response
        .headers()
        .get("profile-update-interval")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .and_then(|hours| hours.checked_mul(3600))
        .filter(|seconds| (60..=31_536_000).contains(seconds));
    Ok(Subscription {
        bytes: bytes(response, MAX_SUBSCRIPTION, HTTP_TIMEOUT, scope).await?,
        interval,
    })
}

async fn get_following(
    mut target: Url,
    request: impl Fn(&Url) -> reqwest::RequestBuilder,
    invalid: impl Fn() -> Failure,
) -> Result<Response, Failure> {
    for _ in 0..=10 {
        let (response, _) = headers(request(&target), HTTP_TIMEOUT, Scope::Operation).await?;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(&invalid)?;
            let next: Url = target.join(location).map_err(|_| invalid())?;
            if (target.scheme() == "https" && next.scheme() != "https")
                || !next.username().is_empty()
                || next.password().is_some()
            {
                return Err(invalid());
            }
            target = subscription_url(next.as_str()).map_err(|_| invalid())?;
            continue;
        }
        check_status(response.status(), Scope::Operation)?;
        return Ok(response);
    }
    Err(invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_success_body() {
        assert_eq!(
            expecting(&Expect::Ip, b"192.0.2.1\n"),
            Some(Some("192.0.2.1".parse().unwrap()))
        );
        assert_eq!(expecting(&Expect::Ip, b"<html>192.0.2.1</html>"), None);
        assert_eq!(
            expecting(&Expect::ExactBody("ready".into()), b"ready"),
            Some(None)
        );
    }

    #[tokio::test]
    async fn redirects_preserve_request_identity_only_at_origin() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/first", origin.local_addr().unwrap());
        let target = format!("http://{}/end", other.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for (listener, output, device) in [
                (&origin, "HTTP/1.1 302 Found\r\nLocation: /second\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(), true),
                (&origin, format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"), true),
                (&other, "HTTP/1.1 200 OK\r\nProfile-Update-Interval: 2\r\nContent-Length: 2\r\n\r\n[]".to_owned(), false),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") { request.push(socket.read_u8().await.unwrap()); }
                let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                assert!(request.starts_with("get "));
                assert!(request.contains("user-agent: happ/4.8.3/linux/"));
                assert_eq!(request.contains("x-hwid:"), device);
                socket.write_all(output.as_bytes()).await.unwrap();
            }
        });
        let result = subscription(&url, None, &Identity::default())
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(result.interval, Some(7200));
        assert_eq!(result.bytes, b"[]");
    }
}
