/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Code related to creating signed URLs for logging in to RDS.
//!
//! For more information, see <https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/UsingWithRDS.IAMDBAuth.Connecting.html>

use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use aws_sigv4::http_request;
use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings};
use aws_sigv4::sign::v4;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::identity::Identity;
use aws_types::region::Region;
use std::fmt;
use std::fmt::Debug;
use std::time::Duration;

const ACTION: &str = "connect";
const SERVICE: &str = "rds-db";

/// A signer that generates an auth token for a database.
///
/// ## Example
///
/// ```ignore
/// use crate::auth_token::{AuthTokenGenerator, Config};
///
/// #[tokio::main]
/// async fn main() {
///    let cfg = aws_config::load_defaults(BehaviorVersion::latest()).await;
///    let generator = AuthTokenGenerator::new(
///        Config::builder()
///            .hostname("zhessler-test-db.cp7a4mblr2ig.us-east-1.rds.amazonaws.com")
///            .port(5432)
///            .username("zhessler")
///            .build()
///            .expect("cfg is valid"),
///    );
///    let token = generator.auth_token(&cfg).await.unwrap();
///    println!("{token}");
/// }
/// ```
#[derive(Debug)]
pub struct AuthTokenGenerator {
    config: Config,
}

/// An auth token usable as a password for an RDS database.
///
/// This struct can be converted into a `&str` using the `Deref` trait or by calling `to_string()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthToken {
    inner: String,
}

impl AuthToken {
    /// Return the auth token as a `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.inner
    }
}

impl fmt::Display for AuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.inner)
    }
}

impl AuthTokenGenerator {
    /// Given a `Config`, create a new RDS database login URL signer.
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    /// Return a signed URL usable as an auth token.
    pub async fn auth_token(
        &self,
        config: &aws_types::sdk_config::SdkConfig,
    ) -> Result<AuthToken, BoxError> {
        let credentials = self
            .config
            .credentials()
            .or(config.credentials_provider())
            .ok_or("credentials are required to create a signed URL for RDS")?
            .provide_credentials()
            .await?;
        let identity: Identity = credentials.into();
        let region = self
            .config
            .region()
            .or(config.region())
            .cloned()
            .unwrap_or_else(|| Region::new("us-east-1"));
        let time = config.time_source().ok_or("a time source is required")?;

        let mut signing_settings = SigningSettings::default();
        signing_settings.expires_in = Some(Duration::from_secs(
            self.config.expires_in().unwrap_or(900).min(900),
        ));
        signing_settings.signature_location = http_request::SignatureLocation::QueryParams;

        let signing_params = v4::SigningParams::builder()
            .identity(&identity)
            .region(region.as_ref())
            .name(SERVICE)
            .time(time.now())
            .settings(signing_settings)
            .build()?;

        // Encode the username so that the whole of it is signed and sent as one `DBUser` value.
        let username = encode_query_value(self.config.username());
        let url = format!(
            "https://{}:{}/?Action={}&DBUser={}",
            self.config.hostname(),
            self.config.port(),
            ACTION,
            username
        );
        let signable_request =
            SignableRequest::new("GET", &url, std::iter::empty(), SignableBody::empty())?;

        let (signing_instructions, _signature) =
            http_request::sign(signable_request, &signing_params.into())?.into_parts();

        let mut url = url::Url::parse(&url)?;
        for (name, value) in signing_instructions.params() {
            url.query_pairs_mut().append_pair(name, value);
        }
        let inner = url.to_string().split_off("https://".len());

        Ok(AuthToken { inner })
    }
}

/// Configuration for an RDS auth URL signer.
#[derive(Debug, Clone)]
pub struct Config {
    /// The AWS credentials to sign requests with.
    ///
    /// Uses the default credential provider chain if not specified.
    credentials: Option<SharedCredentialsProvider>,

    /// The hostname of the database to connect to.
    hostname: String,

    /// The port number the database is listening on.
    port: u64,

    /// The region the database is located in. Uses the region inferred from the runtime if omitted.
    region: Option<Region>,

    /// The username to login as.
    username: String,

    /// The number of seconds the signed URL should be valid for.
    ///
    /// Maxes at 900 seconds.
    expires_in: Option<u64>,
}

impl Config {
    /// Create a new `SignerConfigBuilder`.
    pub fn builder() -> ConfigBuilder {
        ConfigBuilder::default()
    }

    /// The AWS credentials to sign requests with.
    pub fn credentials(&self) -> Option<SharedCredentialsProvider> {
        self.credentials.clone()
    }

    /// The hostname of the database to connect to.
    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    /// The port number the database is listening on.
    pub fn port(&self) -> u64 {
        self.port
    }

    /// The region to sign requests with.
    pub fn region(&self) -> Option<&Region> {
        self.region.as_ref()
    }

    /// The DB username to login as.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// The number of seconds the signed URL should be valid for.
    ///
    /// Maxes out at 900 seconds.
    pub fn expires_in(&self) -> Option<u64> {
        self.expires_in
    }
}

/// A builder for [`Config`]s.
#[derive(Debug, Default)]
pub struct ConfigBuilder {
    /// The AWS credentials to create the auth token with.
    ///
    /// Uses the default credential provider chain if not specified.
    credentials: Option<SharedCredentialsProvider>,

    /// The hostname of the database to connect to.
    hostname: Option<String>,

    /// The port number the database is listening on.
    port: Option<u64>,

    /// The region the database is located in. Uses the region inferred from the runtime if omitted.
    region: Option<Region>,

    /// The database username to login as.
    username: Option<String>,

    /// The number of seconds the auth token should be valid for.
    expires_in: Option<u64>,
}

impl ConfigBuilder {
    /// The AWS credentials to create the auth token with.
    ///
    /// Uses the default credential provider chain if not specified.
    pub fn credentials(mut self, credentials: impl ProvideCredentials + 'static) -> Self {
        self.credentials = Some(SharedCredentialsProvider::new(credentials));
        self
    }

    /// The hostname of the database to connect to.
    ///
    /// This must be a host name or IP address. Set the port with [`port`](Self::port).
    pub fn hostname(mut self, hostname: impl Into<String>) -> Self {
        self.hostname = Some(hostname.into());
        self
    }

    /// The port number the database is listening on.
    ///
    /// This must be at most 65535.
    pub fn port(mut self, port: u64) -> Self {
        self.port = Some(port);
        self
    }

    /// The region the database is located in. Uses the region inferred from the runtime if omitted.
    pub fn region(mut self, region: Region) -> Self {
        self.region = Some(region);
        self
    }

    /// The database username to login as.
    pub fn username(mut self, username: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self
    }

    /// The number of seconds the signed URL should be valid for.
    ///
    /// Maxes out at 900 seconds.
    pub fn expires_in(mut self, expires_in: u64) -> Self {
        self.expires_in = Some(expires_in);
        self
    }

    /// Consume this builder, returning an error if required fields are missing or the
    /// hostname or port is invalid. Otherwise, return a new `SignerConfig`.
    pub fn build(self) -> Result<Config, BoxError> {
        let hostname = self.hostname.ok_or("A hostname is required")?;
        validate_hostname(&hostname)?;
        let port = self.port.ok_or("a port is required")?;
        if port > u64::from(u16::MAX) {
            return Err("the port must be at most 65535".into());
        }
        Ok(Config {
            credentials: self.credentials,
            hostname,
            port,
            region: self.region,
            username: self.username.ok_or("a username is required")?,
            expires_in: self.expires_in,
        })
    }
}

/// Check that `hostname` is a host and nothing else, since it becomes part of the URL that gets
/// signed. The port is set separately.
fn validate_hostname(hostname: &str) -> Result<(), BoxError> {
    if is_valid_host(hostname) {
        Ok(())
    } else {
        Err("the hostname must be a host name or IP address, without a port".into())
    }
}

/// Return true if `host` is a DNS name, an IPv4 address, or an IPv6 address in brackets.
fn is_valid_host(host: &str) -> bool {
    let is_name_or_ip = match host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
    {
        Some(ipv6) => ipv6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        }
    };
    // The token is built with `url`, so the host must parse there too. This rejects names that end
    // in a number but are not an IPv4 address, such as `1.2.3.4.5`.
    is_name_or_ip && url::Host::parse(host).is_ok()
}

/// Percent-encode everything in `value` except the characters RFC 3986 calls unreserved. SigV4
/// encodes query values the same way when it signs, so the token carries the value as signed.
fn encode_query_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod test {
    use super::{AuthTokenGenerator, Config};
    use aws_credential_types::provider::SharedCredentialsProvider;
    use aws_credential_types::Credentials;
    use aws_smithy_async::test_util::ManualTimeSource;
    use aws_types::region::Region;
    use aws_types::SdkConfig;
    use std::time::{Duration, UNIX_EPOCH};

    #[tokio::test]
    async fn signing_works() {
        let time_source = ManualTimeSource::new(UNIX_EPOCH + Duration::from_secs(1724709600));
        let sdk_config = SdkConfig::builder()
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
                "akid", "secret", None, None, "test",
            )))
            .time_source(time_source)
            .build();
        let signer = AuthTokenGenerator::new(
            Config::builder()
                .hostname("prod-instance.us-east-1.rds.amazonaws.com")
                .port(3306)
                .region(Region::new("us-east-1"))
                .username("peccy")
                .build()
                .unwrap(),
        );

        let signed_url = signer.auth_token(&sdk_config).await.unwrap();
        assert_eq!(signed_url.as_str(), "prod-instance.us-east-1.rds.amazonaws.com:3306/?Action=connect&DBUser=peccy&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=akid%2F20240826%2Fus-east-1%2Frds-db%2Faws4_request&X-Amz-Date=20240826T220000Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=dd0cba843009474347af724090233265628ace491ea17ce3eb3da098b983ad89");
    }

    #[tokio::test]
    async fn signing_works_with_encoded_username() {
        let time_source = ManualTimeSource::new(UNIX_EPOCH + Duration::from_secs(1724709600));
        let sdk_config = SdkConfig::builder()
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
                "akid", "secret", None, None, "test",
            )))
            .time_source(time_source)
            .build();
        let signer = AuthTokenGenerator::new(
            Config::builder()
                .hostname("prod-instance.us-east-1.rds.amazonaws.com")
                .port(3306)
                .region(Region::new("us-east-1"))
                .username("jane.doe~1@example.com")
                .build()
                .unwrap(),
        );

        let signed_url = signer.auth_token(&sdk_config).await.unwrap();
        assert_eq!(signed_url.as_str(), "prod-instance.us-east-1.rds.amazonaws.com:3306/?Action=connect&DBUser=jane.doe~1%40example.com&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=akid%2F20240826%2Fus-east-1%2Frds-db%2Faws4_request&X-Amz-Date=20240826T220000Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Signature=3e2137be167fc67421bd390ea91e3a3b78d87ce065570df861f06f79dea66ed0");
    }

    #[tokio::test]
    async fn username_is_one_query_value() {
        let time_source = ManualTimeSource::new(UNIX_EPOCH + Duration::from_secs(1724709600));
        let sdk_config = SdkConfig::builder()
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
                "akid", "secret", None, None, "test",
            )))
            .time_source(time_source)
            .build();
        // Characters that have a meaning in a query string are still part of the username.
        let username = "a&b=c+d%e f~";
        let signer = AuthTokenGenerator::new(
            Config::builder()
                .hostname("prod-instance.us-east-1.rds.amazonaws.com")
                .port(3306)
                .region(Region::new("us-east-1"))
                .username(username)
                .build()
                .unwrap(),
        );

        let signed_url = signer.auth_token(&sdk_config).await.unwrap();
        let (_, query) = signed_url.as_str().split_once('?').unwrap();
        let params: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .filter(|(name, _)| !name.starts_with("X-Amz-"))
            .collect();
        assert_eq!(
            params,
            vec![
                ("Action".to_string(), "connect".to_string()),
                ("DBUser".to_string(), username.to_string()),
            ]
        );
        // Encoded the way SigV4 encodes it for signing: a space is `%20`, and `~` is left as is.
        assert!(
            query.starts_with("Action=connect&DBUser=a%26b%3Dc%2Bd%25e%20f~&"),
            "{signed_url}"
        );
    }

    #[test]
    fn hostname_must_be_a_host() {
        let build = |hostname: &str| {
            Config::builder()
                .hostname(hostname)
                .port(3306)
                .username("peccy")
                .build()
        };
        for hostname in [
            "prod-instance.us-east-1.rds.amazonaws.com",
            "PROD-instance.us-east-1.rds.amazonaws.com.",
            "127.0.0.1",
            "[::1]",
        ] {
            assert!(build(hostname).is_ok(), "`{hostname}` should be accepted");
        }
        for hostname in [
            "",
            "https://prod-instance.us-east-1.rds.amazonaws.com",
            "user@prod-instance.us-east-1.rds.amazonaws.com",
            "prod-instance.us-east-1.rds.amazonaws.com:3306",
            "prod-instance.us-east-1.rds.amazonaws.com/path",
            "prod-instance.us-east-1.rds.amazonaws.com/?a=b",
            "prod-instance.us-east-1.rds.amazonaws.com#fragment",
            "prod instance.us-east-1.rds.amazonaws.com",
            "[not-an-ip]",
            "1.2.3.4.5",
            "256.0.0.1",
            "prod-instance.123",
        ] {
            assert!(build(hostname).is_err(), "`{hostname}` should be rejected");
        }
    }

    #[test]
    fn port_must_be_at_most_65535() {
        let build = |port: u64| {
            Config::builder()
                .hostname("prod-instance.us-east-1.rds.amazonaws.com")
                .port(port)
                .username("peccy")
                .build()
        };
        assert!(build(65535).is_ok());
        assert!(build(65536).is_err());
    }

    #[tokio::test]
    async fn unusable_config_is_an_error() {
        let time_source = ManualTimeSource::new(UNIX_EPOCH + Duration::from_secs(1724709600));
        let sdk_config = SdkConfig::builder()
            .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
                "akid", "secret", None, None, "test",
            )))
            .time_source(time_source)
            .build();
        let hostname = "prod-instance.us-east-1.rds.amazonaws.com";
        let config = |hostname: &str, port: u64| Config {
            credentials: None,
            hostname: hostname.to_string(),
            port,
            region: Some(Region::new("us-east-1")),
            username: "peccy".to_string(),
            expires_in: None,
        };
        let signer = AuthTokenGenerator::new(config(hostname, 3306));
        assert!(signer.auth_token(&sdk_config).await.is_ok());

        // `build()` accepts a username of any length, but one this long does not fit in a URI.
        let signer = AuthTokenGenerator::new(
            Config::builder()
                .hostname(hostname)
                .port(3306)
                .region(Region::new("us-east-1"))
                .username("a".repeat(70_000))
                .build()
                .unwrap(),
        );
        assert!(signer.auth_token(&sdk_config).await.is_err());

        // `build()` rejects these values, so the config is created directly to check that token
        // generation itself returns an error for them. The first is not a valid `http::Uri` and
        // the second is not a valid `url::Url`.
        for (hostname, port) in [
            ("prod instance.us-east-1.rds.amazonaws.com", 3306),
            (hostname, 70000),
        ] {
            let signer = AuthTokenGenerator::new(config(hostname, port));
            let token = signer.auth_token(&sdk_config).await;
            assert!(token.is_err(), "`{hostname}:{port}` should give an error");
        }
    }
}
