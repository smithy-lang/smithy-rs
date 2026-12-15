/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Credentials provider for a local credential daemon
//!
//! A credential daemon is a local process that holds credentials and hands them out over a
//! Unix domain socket. The SDK sends one JSON-RPC 2.0 `credential/get` request per fetch, on a
//! connection of its own, and reads one newline-terminated reply.
//!
//! This provider is part of the profile credentials provider. A profile selects it with the
//! `credential_daemon` key, in the shared config file or the shared credentials file:
//!
//! ```ini
//! [profile dev]
//! credential_daemon = dev
//! ```
//!
//! The socket is looked up on every fetch, and only the first of these locations that applies
//! is used:
//! 1. The path set with [`CredentialDaemonBuilder::socket_path`], if it is an absolute path.
//! 2. `AWS_CREDENTIAL_DAEMON_SOCKET`, if it is an absolute path.
//! 3. `$HOME/.aws/credential-daemon.sock`, if anything is there: a socket, a symbolic link, or
//!    a link whose target is missing. `HOME` is read from the environment, and this location
//!    is skipped when `HOME` is unset, empty or relative.
//!
//! An empty or relative value of location 1 or 2 counts as unset.
//!
//! When no location applies, the provider fails with NOT_RUNNING without dialing. When location
//! 3 is a link whose target is missing, the NOT_RUNNING error names the link and its target.
//! Otherwise the provider dials only the location it found, and a NOT_RUNNING error names it
//! (for location 3, the link's path, not its target).
//!
//! The provider needs the `credential-daemon` cargo feature and a Unix platform. Without them,
//! a profile that sets `credential_daemon` fails with
//! [`CredentialDaemonErrorCode::UnsupportedPlatform`].
//!
//! From behavior version `v2026_12_14`, the default identity cache refreshes these credentials as
//! it refreshes those of the other built-in providers. `REAUTH_REQUIRED`, `CREDENTIAL_NOT_FOUND`, `UNSUPPORTED_MATERIAL`,
//! `INVALID_CONFIG` and `UNSUPPORTED_PLATFORM` are non-recoverable errors: the cache returns them
//! at once. Every other error is recoverable: the cache keeps serving the credentials it holds,
//! and tries again after a backoff.

use aws_credential_types::provider::{self, error::CredentialsError, future, ProvideCredentials};
use std::error::Error;
use std::fmt;

#[cfg(all(feature = "credential-daemon", unix))]
pub use provider_impl::{CredentialDaemonBuilder, CredentialDaemonProvider};

/// Longest daemon message that is kept in an error, in characters.
const MAX_DAEMON_MESSAGE_CHARS: usize = 1024;
/// The most characters of a material type from the credential daemon kept in an error message.
#[allow(dead_code)] // unused without the `credential-daemon` feature
const MAX_MATERIAL_TYPE_CHARS: usize = 64;

/// The kind of a [`CredentialDaemonError`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialDaemonErrorCode {
    /// The credential daemon could not be reached, or it did not reply in time.
    NotRunning,
    /// The credential daemon rejected the request.
    RequestRejected,
    /// The credential daemon needs the user to sign in again.
    ReauthRequired,
    /// The credential daemon does not know the requested credential.
    CredentialNotFound,
    /// The credential daemon returned a kind of credential material this SDK does not support.
    UnsupportedMaterial,
    /// The reply of the credential daemon could not be understood.
    ProtocolError,
    /// The profile that selects the credential daemon is not valid.
    InvalidConfig,
    /// This build of the SDK, or this platform, can not talk to a credential daemon.
    UnsupportedPlatform,
}

impl CredentialDaemonErrorCode {
    /// The code as a string, for example `NOT_RUNNING`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotRunning => "NOT_RUNNING",
            Self::RequestRejected => "REQUEST_REJECTED",
            Self::ReauthRequired => "REAUTH_REQUIRED",
            Self::CredentialNotFound => "CREDENTIAL_NOT_FOUND",
            Self::UnsupportedMaterial => "UNSUPPORTED_MATERIAL",
            Self::ProtocolError => "PROTOCOL_ERROR",
            Self::InvalidConfig => "INVALID_CONFIG",
            Self::UnsupportedPlatform => "UNSUPPORTED_PLATFORM",
        }
    }

    /// True if retrying a fetch that failed with this code can't succeed until the user acts,
    /// for example by signing in again or updating the SDK.
    pub(crate) fn is_non_recoverable(&self) -> bool {
        matches!(
            self,
            Self::ReauthRequired
                | Self::CredentialNotFound
                | Self::UnsupportedMaterial
                | Self::InvalidConfig
                | Self::UnsupportedPlatform
        )
    }
}

impl fmt::Display for CredentialDaemonErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error from getting credentials from a credential daemon.
///
/// See the [module documentation](crate::credential_daemon) for the profile key, the socket
/// lookup and what each [`CredentialDaemonErrorCode`] means.
#[derive(Clone, Debug)]
pub struct CredentialDaemonError {
    code: CredentialDaemonErrorCode,
    message: String,
}

impl CredentialDaemonError {
    pub(crate) fn new(code: CredentialDaemonErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn invalid_config(message: impl Into<String>) -> Self {
        Self::new(CredentialDaemonErrorCode::InvalidConfig, message)
    }

    #[allow(dead_code)] // unused with the `credential-daemon` feature on Unix
    pub(crate) fn unsupported_platform(profile: &str) -> Self {
        Self::new(
            CredentialDaemonErrorCode::UnsupportedPlatform,
            format!(
                "profile `{profile}` sets `credential_daemon`, but this build of the SDK can not \
                 talk to a credential daemon. It needs the `credential-daemon` feature of \
                 `aws-config` and a Unix platform."
            ),
        )
    }

    /// The kind of error.
    pub fn code(&self) -> CredentialDaemonErrorCode {
        self.code
    }
}

impl fmt::Display for CredentialDaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} See the `aws_config::credential_daemon` module docs.",
            self.code, self.message
        )
    }
}

impl Error for CredentialDaemonError {}

impl CredentialDaemonError {
    /// A non-recoverable code becomes [`CredentialsError::NonRecoverable`], so the identity cache
    /// returns it at once. Every other code becomes [`CredentialsError::ProviderError`].
    pub(crate) fn into_credentials_error(self) -> CredentialsError {
        if self.code.is_non_recoverable() {
            CredentialsError::non_recoverable(self)
        } else {
            CredentialsError::provider_error(self)
        }
    }
}

/// True if `name` is a valid credential daemon credential name.
///
/// A name is 1 to 64 characters from `A-Z`, `a-z`, `0-9`, `.`, `_` and `-`, and does not start
/// with `.`.
pub(crate) fn validate_credential_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Drops control characters from a message of the credential daemon, and shortens it.
#[allow(dead_code)] // unused without the `credential-daemon` feature
fn sanitize(message: &str) -> String {
    sanitize_to(message, MAX_DAEMON_MESSAGE_CHARS)
}

/// Drops control characters from text of the credential daemon, and keeps at most `max` characters.
#[allow(dead_code)] // unused without the `credential-daemon` feature
fn sanitize_to(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// A credentials provider that always fails with the same credential daemon error.
///
/// It stands in for the credential daemon provider when a daemon profile is not valid, or when
/// this build can not talk to a credential daemon, so that every call reports the error.
#[derive(Debug)]
pub(crate) struct FailClosedProvider(pub(crate) CredentialDaemonError);

impl ProvideCredentials for FailClosedProvider {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        let result: provider::Result = Err(self.0.clone().into_credentials_error());
        future::ProvideCredentials::ready(result)
    }
}

#[cfg(all(feature = "credential-daemon", unix))]
mod provider_impl {
    use super::{
        sanitize, sanitize_to, validate_credential_name, CredentialDaemonError,
        CredentialDaemonErrorCode as Code, MAX_MATERIAL_TYPE_CHARS,
    };
    use crate::provider_config::ProviderConfig;
    use aws_credential_types::attributes::AccountId;
    use aws_credential_types::credential_feature::AwsCredentialFeature;
    use aws_credential_types::provider::{self, future, ProvideCredentials};
    use aws_credential_types::{Credentials, StaticStabilityEligible};
    use aws_smithy_async::future::timeout::Timeout;
    use aws_smithy_async::rt::sleep::{AsyncSleep, TokioSleep};
    use aws_smithy_json::deserialize::token::{skip_to_end, skip_value};
    use aws_smithy_json::deserialize::{json_token_iter, Token};
    use aws_smithy_json::serialize::JsonObjectWriter;
    use aws_smithy_types::date_time::Format;
    use aws_smithy_types::{DateTime, Number};
    use aws_types::os_shim_internal::Env;
    use std::future::Future;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};
    use tokio::net::UnixStream;

    pub(super) const SOCKET_ENV_VAR: &str = "AWS_CREDENTIAL_DAEMON_SOCKET";
    /// Location 3, relative to `HOME`.
    const HOME_SOCKET: &str = ".aws/credential-daemon.sock";
    /// What to do about a NOT_RUNNING error from the location that was found.
    const START_HINT: &str =
        "Start the credential daemon, or check that its socket is at that path.";

    /// Longest reply line, in bytes, not counting the newline.
    pub(super) const MAX_REPLY_BYTES: usize = 64_000;
    const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
    const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(5);
    const PROVIDER_NAME: &str = "CredentialDaemon";
    const SESSION_CREDENTIALS: &str = "session_credentials";
    /// The most characters of a daemon `data.code` kept in an error message.
    const MAX_DAEMON_CODE_CHARS: usize = 64;

    /// Credentials provider that gets credentials from a local credential daemon
    ///
    /// See the [module documentation](crate::credential_daemon) for the socket lookup.
    #[derive(Debug)]
    pub struct CredentialDaemonProvider {
        credential: String,
        sso_role: Option<(String, String)>,
        socket_path: Option<PathBuf>,
        env: Env,
        connect_timeout: Duration,
        call_timeout: Duration,
    }

    impl CredentialDaemonProvider {
        /// Builder for this credentials provider.
        pub fn builder() -> CredentialDaemonBuilder {
            CredentialDaemonBuilder::default()
        }

        async fn credentials(&self) -> provider::Result {
            self.fetch()
                .await
                .map_err(CredentialDaemonError::into_credentials_error)
        }

        async fn fetch(&self) -> Result<Credentials, CredentialDaemonError> {
            if !validate_credential_name(&self.credential) {
                return Err(CredentialDaemonError::invalid_config(
                    "the credential name is not valid. A credential daemon credential name is \
                     1 to 64 characters from `A-Z`, `a-z`, `0-9`, `.`, `_` and `-`, and does \
                     not start with `.`.",
                ));
            }
            let request = request_line(
                &self.credential,
                self.sso_role
                    .as_ref()
                    .map(|(account, role)| (account.as_str(), role.as_str())),
            );
            let path = resolve_socket(self.socket_path.as_deref(), &self.env)?;
            tracing::debug!(socket = %path.display(), credential = %self.credential, "loading credentials from the credential daemon");
            let reply = call(
                &path,
                request.as_bytes(),
                self.connect_timeout,
                self.call_timeout,
            )
            .await?;
            parse_reply(&reply, &self.credential)
        }
    }

    impl ProvideCredentials for CredentialDaemonProvider {
        fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
        where
            Self: 'a,
        {
            future::ProvideCredentials::new(self.credentials())
        }
    }

    /// Builder for [`CredentialDaemonProvider`]
    #[derive(Debug, Default)]
    pub struct CredentialDaemonBuilder {
        provider_config: Option<ProviderConfig>,
        credential: Option<String>,
        sso_role: Option<(String, String)>,
        socket_path: Option<PathBuf>,
        connect_timeout: Option<Duration>,
        call_timeout: Option<Duration>,
    }

    impl CredentialDaemonBuilder {
        /// Override the configuration used by this provider, such as its environment
        /// variables.
        pub fn configure(mut self, provider_config: &ProviderConfig) -> Self {
            self.provider_config = Some(provider_config.clone());
            self
        }

        /// The name of the credential to ask the credential daemon for.
        pub fn credential(mut self, name: impl Into<String>) -> Self {
            self.credential = Some(name.into());
            self
        }

        /// The SSO account ID and role name to send with the request.
        pub fn sso_role(
            mut self,
            account_id: impl Into<String>,
            role_name: impl Into<String>,
        ) -> Self {
            self.sso_role = Some((account_id.into(), role_name.into()));
            self
        }

        /// The path of the credential daemon's socket.
        ///
        /// It is checked before `AWS_CREDENTIAL_DAEMON_SOCKET` and
        /// `$HOME/.aws/credential-daemon.sock`. An empty or relative path counts as unset.
        pub fn socket_path(mut self, path: impl Into<PathBuf>) -> Self {
            self.socket_path = Some(path.into());
            self
        }

        /// How long to wait for the connection to the credential daemon. Defaults to 1 second.
        pub fn connect_timeout(mut self, timeout: Duration) -> Self {
            self.connect_timeout = Some(timeout);
            self
        }

        /// How long to wait for the whole call, from connecting to reading the reply.
        /// Defaults to 5 seconds.
        pub fn call_timeout(mut self, timeout: Duration) -> Self {
            self.call_timeout = Some(timeout);
            self
        }

        /// Builds a [`CredentialDaemonProvider`].
        ///
        /// The credential name is checked on every fetch, which fails with
        /// [`INVALID_CONFIG`](super::CredentialDaemonErrorCode::InvalidConfig) when it is not
        /// valid.
        pub fn build(self) -> CredentialDaemonProvider {
            let conf = self.provider_config.unwrap_or_default();
            CredentialDaemonProvider {
                credential: self.credential.unwrap_or_default(),
                sso_role: self.sso_role,
                socket_path: self.socket_path,
                env: conf.env(),
                connect_timeout: self.connect_timeout.unwrap_or(DEFAULT_CONNECT_TIMEOUT),
                call_timeout: self.call_timeout.unwrap_or(DEFAULT_CALL_TIMEOUT),
            }
        }
    }

    /// An environment variable, when it is set, Unicode and not empty.
    fn env_value(env: &Env, key: &str) -> Option<String> {
        env.get(key).ok().filter(|value| !value.is_empty())
    }

    /// Finds the socket of the credential daemon. Only the first location that applies is
    /// used, and nothing is tried after a failed dial.
    pub(super) fn resolve_socket(
        socket_path: Option<&Path>,
        env: &Env,
    ) -> Result<PathBuf, CredentialDaemonError> {
        if let Some(path) = socket_path.filter(|path| !path.as_os_str().is_empty()) {
            if path.is_absolute() {
                return Ok(path.to_path_buf());
            }
            tracing::debug!(
                "the socket path setting is ignored because it is not an absolute path: {}",
                path.display()
            );
        }
        if let Some(path) = env_value(env, SOCKET_ENV_VAR) {
            let path = PathBuf::from(path);
            if path.is_absolute() {
                return Ok(path);
            }
            tracing::debug!(
                "`{SOCKET_ENV_VAR}` ignored because it is not an absolute path: {}",
                path.display()
            );
        }
        let Some(link) = env_value(env, "HOME")
            .map(|home| PathBuf::from(home).join(HOME_SOCKET))
            .filter(|path| path.is_absolute())
        else {
            return Err(no_socket());
        };
        // `symlink_metadata` doesn't follow a link, so a dangling link still applies.
        match std::fs::symlink_metadata(&link) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                if let Err(err) = std::fs::metadata(&link) {
                    if err.kind() == io::ErrorKind::NotFound {
                        let target = std::fs::read_link(&link)
                            .map(|target| target.display().to_string())
                            .unwrap_or_else(|_| "an unknown path".to_string());
                        return Err(not_running(format!(
                            "`{}` is a link to `{target}`, which does not exist. Start the \
                             credential daemon, or link its socket to `$HOME/{HOME_SOCKET}`.",
                            link.display()
                        )));
                    }
                }
                Ok(link)
            }
            Ok(_) => Ok(link),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Err(no_socket())
            }
            // Something may be there. Dial it, and let the dial report the error.
            Err(_) => Ok(link),
        }
    }

    /// The NOT_RUNNING error for no location that applies.
    fn no_socket() -> CredentialDaemonError {
        not_running(format!(
            "no credential daemon socket was found. Install the credential daemon or link its \
             socket to `$HOME/{HOME_SOCKET}`, or set `{SOCKET_ENV_VAR}` to the absolute path of \
             its socket."
        ))
    }

    fn not_running(message: String) -> CredentialDaemonError {
        CredentialDaemonError::new(Code::NotRunning, message)
    }

    /// The NOT_RUNNING error for a failed connection or a timeout.
    fn connection_error(message: String) -> CredentialDaemonError {
        not_running(format!("{message} {START_HINT}"))
    }

    fn protocol_error(reason: &str) -> CredentialDaemonError {
        CredentialDaemonError::new(
            Code::ProtocolError,
            format!("the reply of the credential daemon could not be used: {reason}."),
        )
    }

    /// Sends one request line to the credential daemon at `path`, and returns its reply line
    /// without the newline.
    pub(super) async fn call(
        path: &Path,
        request: &[u8],
        connect_timeout: Duration,
        call_timeout: Duration,
    ) -> Result<Vec<u8>, CredentialDaemonError> {
        let inner = async {
            let stream =
                connect_with_timeout(path, UnixStream::connect(path), connect_timeout).await?;
            exchange(&stream, path, request).await
        };
        match Timeout::new(inner, TokioSleep::new().sleep(call_timeout)).await {
            Ok(result) => result,
            Err(_timed_out) => Err(connection_error(format!(
                "the credential daemon at `{}` did not reply within {call_timeout:?} (call timeout).",
                path.display()
            ))),
        }
    }

    pub(super) async fn connect_with_timeout<T>(
        path: &Path,
        connect: impl Future<Output = io::Result<T>>,
        connect_timeout: Duration,
    ) -> Result<T, CredentialDaemonError> {
        match Timeout::new(connect, TokioSleep::new().sleep(connect_timeout)).await {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(err)) => Err(connection_error(format!(
                "could not connect to the credential daemon at `{}` ({}).",
                path.display(),
                err.kind()
            ))),
            Err(_timed_out) => Err(connection_error(format!(
                "could not connect to the credential daemon at `{}` within {connect_timeout:?} (connect timeout).",
                path.display()
            ))),
        }
    }

    async fn exchange(
        stream: &UnixStream,
        path: &Path,
        request: &[u8],
    ) -> Result<Vec<u8>, CredentialDaemonError> {
        let io_error = |err: io::Error| {
            connection_error(format!(
                "the connection to the credential daemon at `{}` failed ({}).",
                path.display(),
                err.kind()
            ))
        };

        let mut written = 0;
        while written < request.len() {
            stream.writable().await.map_err(io_error)?;
            match stream.try_write(&request[written..]) {
                Ok(0) => return Err(io_error(io::ErrorKind::WriteZero.into())),
                Ok(n) => written += n,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Err(io_error(err)),
            }
        }

        // The reply never holds more than `MAX_REPLY_BYTES + 1` bytes.
        let mut reply = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            stream.readable().await.map_err(io_error)?;
            let room = (MAX_REPLY_BYTES + 1 - reply.len()).min(buf.len());
            match stream.try_read(&mut buf[..room]) {
                Ok(0) if reply.is_empty() => {
                    return Err(protocol_error("closed the connection without replying"))
                }
                Ok(0) => return Err(protocol_error("reply was not newline-terminated")),
                Ok(n) => {
                    let chunk = &buf[..n];
                    let newline = chunk.iter().position(|b| *b == b'\n');
                    reply.extend_from_slice(&chunk[..newline.unwrap_or(n)]);
                    if reply.len() > MAX_REPLY_BYTES {
                        return Err(protocol_error(&format!(
                            "reply exceeded {MAX_REPLY_BYTES} bytes"
                        )));
                    }
                    if newline.is_some() {
                        return Ok(reply);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Err(io_error(err)),
            }
        }
    }

    /// The `credential/get` request line, newline included.
    pub(super) fn request_line(credential: &str, sso_role: Option<(&str, &str)>) -> String {
        let mut out = String::new();
        let mut request = JsonObjectWriter::new(&mut out);
        request.key("jsonrpc").string("2.0");
        request.key("id").number(Number::PosInt(1));
        request.key("method").string("credential/get");
        let mut params = request.key("params").start_object();
        params.key("credential").string(credential);
        if let Some((account_id, role_name)) = sso_role {
            params.key("account_id").string(account_id);
            params.key("role_name").string(role_name);
        }
        params.finish();
        request.finish();
        out.push('\n');
        out
    }

    type Tokens<'a> = std::iter::Peekable<aws_smithy_json::deserialize::JsonTokenIterator<'a>>;

    const NOT_JSON: &str = "reply is not valid JSON";

    fn next_token<'a>(tokens: &mut Tokens<'a>) -> Result<Option<Token<'a>>, CredentialDaemonError> {
        tokens
            .next()
            .transpose()
            .map_err(|_| protocol_error(NOT_JSON))
    }

    fn skip(tokens: &mut Tokens<'_>) -> Result<(), CredentialDaemonError> {
        skip_value(tokens).map_err(|_| protocol_error(NOT_JSON))
    }

    /// Reads the next object key, or `None` at the end of the object.
    fn next_key(tokens: &mut Tokens<'_>) -> Result<Option<String>, CredentialDaemonError> {
        match next_token(tokens)? {
            Some(Token::EndObject { .. }) => Ok(None),
            Some(Token::ObjectKey { key, .. }) => key
                .to_unescaped()
                .map(|key| Some(key.into_owned()))
                .map_err(|_| protocol_error(NOT_JSON)),
            _ => Err(protocol_error(NOT_JSON)),
        }
    }

    /// Reads a string value. `null` reads as `None`, and any other value is an error.
    fn optional_string(
        tokens: &mut Tokens<'_>,
        wrong_type: &'static str,
    ) -> Result<Option<String>, CredentialDaemonError> {
        match next_token(tokens)? {
            Some(Token::ValueString { value, .. }) => value
                .to_unescaped()
                .map(|value| Some(value.into_owned()))
                .map_err(|_| protocol_error(NOT_JSON)),
            Some(Token::ValueNull { .. }) => Ok(None),
            Some(Token::StartObject { .. }) | Some(Token::StartArray { .. }) => {
                skip_to_end(tokens).map_err(|_| protocol_error(NOT_JSON))?;
                Err(protocol_error(wrong_type))
            }
            Some(_) => Err(protocol_error(wrong_type)),
            None => Err(protocol_error(NOT_JSON)),
        }
    }

    /// Consumes the start of an object, or returns false (and skips the value) for `null`.
    fn start_object(
        tokens: &mut Tokens<'_>,
        wrong_type: &'static str,
    ) -> Result<bool, CredentialDaemonError> {
        match next_token(tokens)? {
            Some(Token::StartObject { .. }) => Ok(true),
            Some(Token::ValueNull { .. }) => Ok(false),
            Some(Token::StartArray { .. }) => {
                skip_to_end(tokens).map_err(|_| protocol_error(NOT_JSON))?;
                Err(protocol_error(wrong_type))
            }
            Some(_) => Err(protocol_error(wrong_type)),
            None => Err(protocol_error(NOT_JSON)),
        }
    }

    #[derive(Default)]
    struct Material {
        kind: Option<String>,
        access_key_id: Option<String>,
        secret_access_key: Option<String>,
        session_token: Option<String>,
        account_id: Option<String>,
    }

    #[derive(Default)]
    struct ReplyResult {
        expires_at: Option<String>,
        material: Option<Material>,
    }

    #[derive(Default)]
    struct ReplyError {
        message: Option<String>,
        code: Option<String>,
    }

    fn parse_material(tokens: &mut Tokens<'_>) -> Result<Material, CredentialDaemonError> {
        let mut material = Material::default();
        const WRONG: &str = "a `result.material` field is not a string";
        while let Some(key) = next_key(tokens)? {
            match key.as_str() {
                "type" => material.kind = optional_string(tokens, WRONG)?,
                "access_key_id" => material.access_key_id = optional_string(tokens, WRONG)?,
                "secret_access_key" => material.secret_access_key = optional_string(tokens, WRONG)?,
                "session_token" => material.session_token = optional_string(tokens, WRONG)?,
                "account_id" => material.account_id = optional_string(tokens, WRONG)?,
                _ => skip(tokens)?,
            }
        }
        Ok(material)
    }

    fn parse_result(tokens: &mut Tokens<'_>) -> Result<ReplyResult, CredentialDaemonError> {
        let mut result = ReplyResult::default();
        while let Some(key) = next_key(tokens)? {
            match key.as_str() {
                "expires_at" => {
                    result.expires_at =
                        optional_string(tokens, "`result.expires_at` is not a string")?
                }
                "material" => {
                    result.material = if start_object(tokens, "`result.material` is not an object")?
                    {
                        Some(parse_material(tokens)?)
                    } else {
                        None
                    }
                }
                _ => skip(tokens)?,
            }
        }
        Ok(result)
    }

    fn parse_error(tokens: &mut Tokens<'_>) -> Result<ReplyError, CredentialDaemonError> {
        let mut error = ReplyError::default();
        while let Some(key) = next_key(tokens)? {
            match key.as_str() {
                "message" => {
                    error.message = optional_string(tokens, "`error.message` is not a string")?
                }
                "data" => {
                    if matches!(tokens.peek(), Some(Ok(Token::StartObject { .. }))) {
                        next_token(tokens)?;
                        while let Some(key) = next_key(tokens)? {
                            match key.as_str() {
                                "code" => {
                                    error.code = optional_string(
                                        tokens,
                                        "`error.data.code` is not a string",
                                    )?
                                }
                                _ => skip(tokens)?,
                            }
                        }
                    } else {
                        skip(tokens)?
                    }
                }
                _ => skip(tokens)?,
            }
        }
        Ok(error)
    }

    /// Parses `expires_at`: an RFC 3339 timestamp in UTC (`Z`), with 0 to 9 fractional digits.
    fn parse_expires_at(expires_at: &str) -> Option<SystemTime> {
        let without_zone = expires_at.strip_suffix('Z')?;
        if let Some((_, fraction)) = without_zone.split_once('.') {
            if !(1..=9).contains(&fraction.len()) || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        let date_time = DateTime::from_str(expires_at, Format::DateTime).ok()?;
        SystemTime::try_from(date_time).ok()
    }

    /// Parses the reply line of the credential daemon.
    ///
    /// No error from here holds content of the reply, except the sanitized error message of the
    /// daemon.
    pub(super) fn parse_reply(
        line: &[u8],
        credential: &str,
    ) -> Result<Credentials, CredentialDaemonError> {
        let line =
            std::str::from_utf8(line).map_err(|_| protocol_error("reply is not valid UTF-8"))?;
        let mut tokens = json_token_iter(line.as_bytes()).peekable();
        if !matches!(next_token(&mut tokens)?, Some(Token::StartObject { .. })) {
            return Err(protocol_error("reply is not a JSON object"));
        }
        let mut jsonrpc_ok = false;
        let mut result = None;
        let mut error = None;
        while let Some(key) = next_key(&mut tokens)? {
            match key.as_str() {
                "jsonrpc" => {
                    jsonrpc_ok = matches!(
                        tokens.peek(),
                        Some(Ok(Token::ValueString { value, .. })) if value.as_escaped_str() == "2.0"
                    );
                    skip(&mut tokens)?;
                }
                // A `null` `result` or `error` counts as absent.
                "result" => {
                    if start_object(&mut tokens, "`result` is not an object")? {
                        result = Some(parse_result(&mut tokens)?);
                    }
                }
                "error" => {
                    if start_object(&mut tokens, "`error` is not an object")? {
                        error = Some(parse_error(&mut tokens)?);
                    }
                }
                _ => skip(&mut tokens)?,
            }
        }
        if next_token(&mut tokens)?.is_some() {
            return Err(protocol_error("reply holds more than one JSON value"));
        }
        if !jsonrpc_ok {
            return Err(protocol_error("`jsonrpc` is not \"2.0\""));
        }
        match (result, error) {
            (Some(_), Some(_)) => Err(protocol_error("reply holds both `result` and `error`")),
            (None, None) => Err(protocol_error("reply holds neither `result` nor `error`")),
            (None, Some(error)) => Err(error_reply(error, credential)),
            (Some(result), None) => credentials_from_result(result),
        }
    }

    fn error_reply(error: ReplyError, credential: &str) -> CredentialDaemonError {
        let code = match error.code.as_deref() {
            Some("REAUTH_REQUIRED") => Code::ReauthRequired,
            Some("CREDENTIAL_NOT_FOUND") => Code::CredentialNotFound,
            _ => Code::RequestRejected,
        };
        let mut message = if code == Code::CredentialNotFound {
            format!("the credential daemon has no credential `{credential}` for this user")
        } else {
            format!("the credential daemon could not provide credential `{credential}`")
        };
        if code == Code::RequestRejected {
            if let Some(daemon_code) = error
                .code
                .as_deref()
                .filter(|daemon_code| *daemon_code != "REQUEST_REJECTED")
            {
                message.push_str(&format!(
                    " (daemon code `{}`)",
                    sanitize_to(daemon_code, MAX_DAEMON_CODE_CHARS)
                ));
            }
        }
        if let Some(daemon_message) = error.message {
            message.push_str(": ");
            message.push_str(&sanitize(&daemon_message));
        }
        message.push('.');
        if matches!(code, Code::ReauthRequired | Code::CredentialNotFound) {
            message.push_str(" Sign in again.");
        }
        CredentialDaemonError::new(code, message)
    }

    fn credentials_from_result(result: ReplyResult) -> Result<Credentials, CredentialDaemonError> {
        let material = result
            .material
            .ok_or_else(|| protocol_error("missing `result.material`"))?;
        let kind = material
            .kind
            .filter(|value| !value.is_empty())
            .ok_or_else(|| protocol_error("missing `result.material.type`"))?;
        if kind != SESSION_CREDENTIALS {
            return Err(CredentialDaemonError::new(
                Code::UnsupportedMaterial,
                format!(
                    "this SDK version doesn't support material type `{}` from the credential \
                     daemon. Update the SDK.",
                    sanitize_to(&kind, MAX_MATERIAL_TYPE_CHARS)
                ),
            ));
        }
        let access_key_id = material
            .access_key_id
            .filter(|value| !value.is_empty())
            .ok_or_else(|| protocol_error("missing `result.material.access_key_id`"))?;
        let secret_access_key = material
            .secret_access_key
            .filter(|value| !value.is_empty())
            .ok_or_else(|| protocol_error("missing `result.material.secret_access_key`"))?;
        let expires_at = result
            .expires_at
            .ok_or_else(|| protocol_error("missing `result.expires_at`"))?;
        let expiry = parse_expires_at(&expires_at).ok_or_else(|| {
            protocol_error("`result.expires_at` is not an RFC 3339 timestamp in UTC")
        })?;

        let mut builder = Credentials::builder()
            .access_key_id(access_key_id)
            .secret_access_key(secret_access_key)
            .expiry(expiry)
            .provider_name(PROVIDER_NAME);
        builder.set_session_token(material.session_token.filter(|value| !value.is_empty()));
        builder.set_account_id(
            material
                .account_id
                .filter(|value| !value.is_empty())
                .map(AccountId::from),
        );
        let mut credentials = builder.build();
        credentials
            .get_property_mut_or_default::<Vec<AwsCredentialFeature>>()
            .push(AwsCredentialFeature::CredentialDaemon);
        // The identity cache gives these credentials static stability, as it does for the other
        // built-in providers. The provider keeps no copy of its own, so after a service rejects
        // them the next refresh calls the credential daemon, and the cache needs no invalidation
        // hook.
        credentials.set_property(StaticStabilityEligible::default());
        Ok(credentials)
    }
}

#[cfg(test)]
mod test {
    use super::{sanitize, validate_credential_name, CredentialDaemonErrorCode};

    #[test]
    fn credential_names() {
        for valid in ["a", "dev", "A.b_c-1", "dev.", "0", &"a".repeat(64)] {
            assert!(validate_credential_name(valid), "{valid}");
        }
        for invalid in ["", ".dev", "a/b", "a b", "dév", "a\n", &"a".repeat(65)] {
            assert!(!validate_credential_name(invalid), "{invalid}");
        }
    }

    #[test]
    fn sanitize_drops_control_characters_and_shortens() {
        assert_eq!("bad thing", sanitize("\u{7}bad\n \u{1b}thing\u{9b}\r"));
        assert_eq!(1024, sanitize(&"é".repeat(2000)).chars().count());
    }

    #[test]
    fn non_recoverable_codes() {
        use CredentialDaemonErrorCode::*;
        for code in [NotRunning, RequestRejected, ProtocolError] {
            assert!(!code.is_non_recoverable(), "{code}");
            let err = super::CredentialDaemonError::new(code, "m").into_credentials_error();
            assert!(!err.is_non_recoverable(), "{code}");
        }
        for code in [
            ReauthRequired,
            CredentialNotFound,
            UnsupportedMaterial,
            InvalidConfig,
            UnsupportedPlatform,
        ] {
            assert!(code.is_non_recoverable(), "{code}");
            let err = super::CredentialDaemonError::new(code, "m").into_credentials_error();
            assert!(err.is_non_recoverable(), "{code}");
        }
    }

    #[test]
    fn display_has_code_and_doc_link() {
        let err = super::CredentialDaemonError::invalid_config("bad profile.");
        assert_eq!(
            "INVALID_CONFIG: bad profile. See the `aws_config::credential_daemon` module docs.",
            err.to_string()
        );
        assert_eq!(CredentialDaemonErrorCode::InvalidConfig, err.code());
    }
}

#[cfg(all(test, feature = "credential-daemon", unix))]
mod provider_test {
    use super::provider_impl::{
        call, connect_with_timeout, parse_reply, request_line, resolve_socket, MAX_REPLY_BYTES,
        SOCKET_ENV_VAR,
    };
    use super::{
        CredentialDaemonError, CredentialDaemonErrorCode as Code, CredentialDaemonProvider,
    };
    use crate::provider_config::ProviderConfig;
    use aws_credential_types::credential_feature::AwsCredentialFeature;
    use aws_credential_types::provider::error::CredentialsError;
    use aws_credential_types::provider::ProvideCredentials;
    use aws_credential_types::provider::SharedCredentialsProvider;
    use aws_credential_types::{Credentials, StaticStabilityEligible};
    use aws_runtime::static_stability::StaticStabilityCache;
    use aws_smithy_async::rt::sleep::TokioSleep;
    use aws_smithy_async::test_util::ManualTimeSource;
    use aws_smithy_runtime_api::box_error::BoxError;
    use aws_smithy_runtime_api::client::identity::{
        Identity, ResolveCachedIdentity, SharedIdentityCache, SharedIdentityResolver,
    };
    use aws_smithy_runtime_api::client::runtime_components::{
        RuntimeComponents, RuntimeComponentsBuilder,
    };
    use aws_smithy_types::config_bag::ConfigBag;
    use aws_smithy_types::date_time::Format;
    use aws_smithy_types::DateTime;
    use aws_types::os_shim_internal::Env;
    use std::error::Error;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    /// What every NOT_RUNNING error from a dial says
    const START_HINT: &str =
        "Start the credential daemon, or check that its socket is at that path.";

    /// A temporary directory, removed on drop
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "cd-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// What the fake credential daemon does on a connection, after reading the request line
    #[derive(Clone)]
    enum Behavior {
        /// Write these bytes, then close
        Reply(Vec<u8>),
        /// Never reply
        Silent,
    }

    fn reply_line(line: impl Into<String>) -> Behavior {
        let mut line = line.into();
        line.push('\n');
        Behavior::Reply(line.into_bytes())
    }

    struct FakeDaemon {
        socket: PathBuf,
        requests: Arc<Mutex<Vec<String>>>,
        _dir: TempDir,
    }

    impl FakeDaemon {
        /// Serves `behaviors` in order, one per connection. The last one repeats.
        fn start(behaviors: Vec<Behavior>) -> Self {
            let dir = TempDir::new();
            let socket = dir.path().join("daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let recorded = requests.clone();
            tokio::spawn(async move {
                let mut index = 0;
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let behavior = behaviors[index.min(behaviors.len() - 1)].clone();
                    index += 1;
                    let recorded = recorded.clone();
                    tokio::spawn(async move {
                        let (read, mut write) = stream.into_split();
                        let mut line = String::new();
                        let _ = BufReader::new(read).read_line(&mut line).await;
                        recorded.lock().unwrap().push(line);
                        match behavior {
                            Behavior::Reply(bytes) => {
                                let _ = write.write_all(&bytes).await;
                            }
                            Behavior::Silent => {
                                tokio::time::sleep(Duration::from_secs(60)).await;
                            }
                        }
                    });
                }
            });
            Self {
                socket,
                requests,
                _dir: dir,
            }
        }

        fn env(&self) -> Env {
            Env::from_slice(&[(SOCKET_ENV_VAR, self.socket.to_str().unwrap())])
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    fn rfc3339(time: SystemTime) -> String {
        DateTime::from(time).fmt(Format::DateTime).unwrap()
    }

    fn in_15_minutes() -> String {
        rfc3339(SystemTime::now() + Duration::from_secs(900))
    }

    fn success(expires_at: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"credential":"dev","expires_at":"{expires_at}","material":{{"type":"session_credentials","access_key_id":"ASIADAEMON","secret_access_key":"secret","session_token":"token","account_id":"123456789012"}}}}}}"#
        )
    }

    fn error_reply(data: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":-32000,"message":"daemon says no"{data}}}}}"#
        )
    }

    fn provider(env: Env) -> CredentialDaemonProvider {
        CredentialDaemonProvider::builder()
            .configure(&ProviderConfig::empty().with_env(env))
            .credential("dev")
            .build()
    }

    fn daemon_error(err: &CredentialsError) -> &CredentialDaemonError {
        let mut source: Option<&(dyn Error + 'static)> = Some(err);
        while let Some(err) = source {
            if let Some(daemon_error) = err.downcast_ref::<CredentialDaemonError>() {
                return daemon_error;
            }
            source = err.source();
        }
        panic!("no credential daemon error in {err:?}")
    }

    fn parse_err(line: &str) -> CredentialDaemonError {
        parse_reply(line.as_bytes(), "dev").expect_err("reply should be rejected")
    }

    #[tokio::test]
    async fn success_with_all_fields() {
        let expires_at = "2099-01-02T03:04:05Z";
        let daemon = FakeDaemon::start(vec![reply_line(success(expires_at))]);
        let creds = provider(daemon.env()).provide_credentials().await.unwrap();
        assert_eq!("ASIADAEMON", creds.access_key_id());
        assert_eq!("secret", creds.secret_access_key());
        assert_eq!(Some("token"), creds.session_token());
        assert_eq!(
            Some("123456789012"),
            creds.account_id().map(|id| id.as_str())
        );
        assert_eq!(
            Some(UNIX_EPOCH + Duration::from_secs(4_071_006_245)),
            creds.expiry()
        );
        assert_eq!(
            Some(&vec![AwsCredentialFeature::CredentialDaemon]),
            creds.get_property::<Vec<AwsCredentialFeature>>()
        );
        assert_eq!(
            vec!["{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"credential/get\",\"params\":{\"credential\":\"dev\"}}\n".to_string()],
            daemon.requests()
        );
    }

    #[test]
    fn success_without_optional_fields_and_with_unknown_fields() {
        let line = format!(
            r#"{{"extra":{{"a":[1,{{"b":null}}]}},"jsonrpc":"2.0","result":{{"material":{{"secret_access_key":"secret","more":[true],"type":"session_credentials","access_key_id":"AKIDAEMON"}},"credential":"dev","expires_at":"{}","later":{{}}}},"id":1,"z":"y"}}"#,
            in_15_minutes()
        );
        let creds = parse_reply(line.as_bytes(), "dev").unwrap();
        assert_eq!("AKIDAEMON", creds.access_key_id());
        assert_eq!(None, creds.session_token());
        assert_eq!(None, creds.account_id());
    }

    // Case `reply-id-and-name-not-checked`: the reply on a connection is for its one request, so
    // the reply's `id` and `result.credential` are not compared with the request's.
    #[tokio::test]
    async fn reply_id_and_name_not_checked() {
        let line = success(&in_15_minutes())
            .replace(r#""id":1"#, r#""id":999"#)
            .replace(r#""credential":"dev""#, r#""credential":"other""#);
        let daemon = FakeDaemon::start(vec![reply_line(line)]);
        let creds = provider(daemon.env()).provide_credentials().await.unwrap();
        assert_eq!("ASIADAEMON", creds.access_key_id());
        assert_eq!("secret", creds.secret_access_key());
        assert_eq!(Some("token"), creds.session_token());
        assert_eq!(
            Some("123456789012"),
            creds.account_id().map(|id| id.as_str())
        );

        let ok = success(&in_15_minutes());
        for id in [r#""id":"1""#, r#""id":1.0"#, r#""id":-1"#, r#""id":null"#] {
            let line = ok.replace(r#""id":1"#, id);
            let creds = parse_reply(line.as_bytes(), "dev").unwrap();
            assert_eq!("ASIADAEMON", creds.access_key_id(), "{line}");
        }
        let line = ok.replace(r#""id":1,"#, "");
        let creds = parse_reply(line.as_bytes(), "dev").unwrap();
        assert_eq!("ASIADAEMON", creds.access_key_id(), "{line}");
    }

    #[test]
    fn request_line_escapes_and_carries_sso_params() {
        assert_eq!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"credential/get\",\"params\":{\"credential\":\"dev\",\"account_id\":\"01\\\"23\",\"role_name\":\"role\\\\name\\n\"}}\n",
            request_line("dev", Some(("01\"23", "role\\name\n")))
        );
    }

    #[tokio::test]
    async fn sso_params_are_sent() {
        let daemon = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        CredentialDaemonProvider::builder()
            .configure(&ProviderConfig::empty().with_env(daemon.env()))
            .credential("dev")
            .sso_role("0123", "role")
            .build()
            .provide_credentials()
            .await
            .unwrap();
        assert_eq!(
            vec!["{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"credential/get\",\"params\":{\"credential\":\"dev\",\"account_id\":\"0123\",\"role_name\":\"role\"}}\n".to_string()],
            daemon.requests()
        );
    }

    // Case `reauth-required-sso`
    #[tokio::test]
    async fn reauth_required_sso() {
        let daemon = FakeDaemon::start(vec![reply_line(
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"daemon error","data":{"code":"REAUTH_REQUIRED"}}}"#,
        )]);
        let err = CredentialDaemonProvider::builder()
            .configure(&ProviderConfig::empty().with_env(daemon.env()))
            .credential("corp")
            .sso_role("111111111111", "ReadOnly")
            .build()
            .provide_credentials()
            .await
            .unwrap_err();
        assert!(err.is_non_recoverable(), "{err:?}");
        let err = daemon_error(&err);
        assert_eq!(Code::ReauthRequired, err.code());
        assert!(err.to_string().contains("daemon error"), "{err}");
        assert!(err.to_string().contains("Sign in again."), "{err}");
        assert_eq!(
            vec!["{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"credential/get\",\"params\":{\"credential\":\"corp\",\"account_id\":\"111111111111\",\"role_name\":\"ReadOnly\"}}\n".to_string()],
            daemon.requests()
        );
    }

    #[test]
    fn expires_at_formats() {
        let base = UNIX_EPOCH + Duration::from_secs(4_071_006_245);
        for (expires_at, nanos) in [
            ("2099-01-02T03:04:05Z", 0),
            ("2099-01-02T03:04:05.123Z", 123_000_000),
            ("2099-01-02T03:04:05.123456789Z", 123_456_789),
        ] {
            let creds = parse_reply(success(expires_at).as_bytes(), "dev").unwrap();
            assert_eq!(
                Some(base + Duration::from_nanos(nanos)),
                creds.expiry(),
                "{expires_at}"
            );
        }
        for expires_at in [
            "2099-01-02T03:04:05.1234567891Z",
            "2099-01-02T03:04:05.Z",
            "2099-01-02T03:04:05+01:00",
            "2099-01-02T03:04:05",
            "2099-01-02T03:04:05z",
            "2099-01-02 03:04:05Z",
            "",
        ] {
            let err = parse_err(&success(expires_at));
            assert_eq!(Code::ProtocolError, err.code(), "{expires_at}");
            assert!(err.to_string().contains("`result.expires_at`"), "{err}");
        }
        let missing = success("x").replace(r#""expires_at":"x","#, "");
        let null = success("x").replace(r#""expires_at":"x","#, r#""expires_at":null,"#);
        for line in [missing, null] {
            let err = parse_err(&line);
            assert_eq!(Code::ProtocolError, err.code(), "{line}");
            assert!(
                err.to_string().contains("missing `result.expires_at`"),
                "{err}"
            );
        }
    }

    #[test]
    fn error_codes() {
        const PLAIN: &str = "could not provide credential `dev`: daemon says no.";
        for (data, code, expected) in [
            (
                r#","data":{"code":"REAUTH_REQUIRED"}"#,
                Code::ReauthRequired,
                "could not provide credential `dev`: daemon says no. Sign in again.",
            ),
            (
                r#","data":{"code":"CREDENTIAL_NOT_FOUND","x":1}"#,
                Code::CredentialNotFound,
                "has no credential `dev` for this user: daemon says no. Sign in again.",
            ),
            (
                r#","data":{"code":"REQUEST_REJECTED"}"#,
                Code::RequestRejected,
                PLAIN,
            ),
            (
                r#","data":{"code":"SOMETHING_ELSE"}"#,
                Code::RequestRejected,
                "could not provide credential `dev` (daemon code `SOMETHING_ELSE`): daemon says no.",
            ),
            (
                r#","data":"not an object""#,
                Code::RequestRejected,
                PLAIN,
            ),
            ("", Code::RequestRejected, PLAIN),
        ] {
            let err = parse_err(&error_reply(data));
            assert_eq!(code, err.code(), "{data}");
            assert!(err.to_string().contains(expected), "{err}");
        }
        // without a daemon message, the message still says what to do
        for (code, expected) in [
            (
                "REAUTH_REQUIRED",
                "REAUTH_REQUIRED: the credential daemon could not provide credential `dev`. Sign in again.",
            ),
            (
                "CREDENTIAL_NOT_FOUND",
                "CREDENTIAL_NOT_FOUND: the credential daemon has no credential `dev` for this user. Sign in again.",
            ),
        ] {
            let err = parse_err(&format!(
                r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":-32000,"data":{{"code":"{code}"}}}}}}"#
            ));
            assert!(err.to_string().starts_with(expected), "{err}");
        }
        // a standard JSON-RPC error without a message
        let err = parse_err(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601}}"#);
        assert_eq!(Code::RequestRejected, err.code());
        assert_eq!(
            "REQUEST_REJECTED: the credential daemon could not provide credential `dev`. See the `aws_config::credential_daemon` module docs.",
            err.to_string()
        );
    }

    #[test]
    fn unknown_domain_code() {
        let err = parse_err(
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"something new","data":{"code":"FOO"}}}"#,
        );
        assert_eq!(Code::RequestRejected, err.code());
        let message = err.to_string();
        assert!(message.contains("something new"), "{message}");
        assert!(message.contains("FOO"), "{message}");
        assert_eq!(
            "REQUEST_REJECTED: the credential daemon could not provide credential `dev` (daemon code `FOO`): something new. See the `aws_config::credential_daemon` module docs.",
            message
        );
        // the daemon's code is sanitized and shortened
        let err = parse_err(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"error":{{"message":"m","data":{{"code":"F\u0007O\nO{}"}}}}}}"#,
            "X".repeat(100)
        ));
        let message = err.to_string();
        assert!(!message.chars().any(char::is_control), "{message:?}");
        assert!(
            message.contains(&format!("`FOO{}`", "X".repeat(61))),
            "{message}"
        );
        assert!(!message.contains(&"X".repeat(62)), "{message}");
    }

    #[test]
    fn error_message_is_sanitized() {
        let err = parse_err(
            r#"{"jsonrpc":"2.0","id":1,"error":{"message":"\u0007sign\n in\u009b again","data":{"code":"REAUTH_REQUIRED"}}}"#,
        );
        assert_eq!(Code::ReauthRequired, err.code());
        let message = err.to_string();
        assert!(message.contains(": sign in again."), "{message}");
        assert!(!message.chars().any(char::is_control), "{message:?}");
    }

    // A `null` `result` or `error` counts as absent.
    #[test]
    fn null_result_or_error_is_absent() {
        let err = parse_err(
            r#"{"jsonrpc":"2.0","id":1,"result":null,"error":{"message":"m","data":{"code":"CREDENTIAL_NOT_FOUND"}}}"#,
        );
        assert_eq!(Code::CredentialNotFound, err.code(), "{err}");
        assert!(err.to_string().contains("`dev` for this user: m."), "{err}");

        let line = success(&in_15_minutes()).replace(r#""id":1,"#, r#""id":1,"error":null,"#);
        assert!(line.contains(r#""error":null"#));
        let creds = parse_reply(line.as_bytes(), "dev").unwrap();
        assert_eq!("ASIADAEMON", creds.access_key_id());
        assert_eq!("secret", creds.secret_access_key());

        // `error: null` after `result`
        let ok = success(&in_15_minutes());
        let line = format!(r#"{},"error":null}}"#, &ok[..ok.len() - 1]);
        let creds = parse_reply(line.as_bytes(), "dev").unwrap();
        assert_eq!("ASIADAEMON", creds.access_key_id());

        let err = parse_err(r#"{"jsonrpc":"2.0","id":1,"error":null}"#);
        assert_eq!(Code::ProtocolError, err.code());
        assert!(err.to_string().contains("neither"), "{err}");
    }

    #[test]
    fn unsupported_material() {
        let err = parse_err(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"expires_at":"{}","material":{{"type":"PLANTED_type"}}}}}}"#,
            in_15_minutes()
        ));
        assert_eq!(Code::UnsupportedMaterial, err.code());
        assert_eq!(
            "UNSUPPORTED_MATERIAL: this SDK version doesn't support material type `PLANTED_type` \
             from the credential daemon. Update the SDK. See the `aws_config::credential_daemon` module docs.",
            err.to_string()
        );
        // no other fields are needed for an unsupported type
        let err = parse_err(r#"{"jsonrpc":"2.0","id":1,"result":{"material":{"type":"x509"}}}"#);
        assert_eq!(Code::UnsupportedMaterial, err.code());
        assert!(err.to_string().contains("material type `x509`"), "{err}");
        // control characters in the type are dropped
        let err = parse_err(
            r#"{"jsonrpc":"2.0","id":1,"result":{"material":{"type":"acc\u0007ess\n_tok\u009ben\r"}}}"#,
        );
        assert_eq!(Code::UnsupportedMaterial, err.code());
        let message = err.to_string();
        assert!(
            message.contains("material type `access_token`"),
            "{message}"
        );
        assert!(message.contains("Update the SDK."), "{message}");
        assert!(!message.chars().any(char::is_control), "{message:?}");
        // a long type is shortened
        let long = "b".repeat(500);
        let err = parse_err(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"material":{{"type":"{long}"}}}}}}"#
        ));
        assert!(
            err.to_string()
                .contains(&format!("material type `{}`", "b".repeat(64))),
            "{err}"
        );
        assert!(!err.to_string().contains(&"b".repeat(65)), "{err}");
    }

    #[test]
    fn protocol_errors_do_not_echo_the_reply() {
        let ok = success(&in_15_minutes());
        let cases: Vec<(String, &str)> = vec![
            (
                r#"{"jsonrpc":"2.0","id":1,"result":PLANTED}"#.into(),
                "not valid JSON",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"result":{"PLANTED":"#.into(),
                "not valid JSON",
            ),
            (r#""PLANTED""#.into(), "not a JSON object"),
            (r#"["PLANTED"]"#.into(), "not a JSON object"),
            (ok.replace(r#""2.0""#, r#""PLANTED""#), "`jsonrpc`"),
            (
                ok.replace(r#""jsonrpc":"2.0","#, r#""PLANTED":1,"#),
                "`jsonrpc`",
            ),
            (ok.replace(r#""2.0""#, r#"{"PLANTED":2}"#), "`jsonrpc`"),
            (
                ok.replace(r#""id":1,"#, r#""id":1,"error":{"message":"PLANTED"},"#),
                "both `result` and `error`",
            ),
            (r#"{"jsonrpc":"2.0","id":1,"PLANTED":{}}"#.into(), "neither"),
            (
                r#"{"jsonrpc":"2.0","id":1,"result":"PLANTED"}"#.into(),
                "`result` is not an object",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"result":null}"#.into(),
                "neither",
            ),
            (r#"{"jsonrpc":"2.0","id":1,"error":null}"#.into(), "neither"),
            (
                r#"{"jsonrpc":"2.0","id":1,"error":["PLANTED"]}"#.into(),
                "`error` is not an object",
            ),
            (
                ok.replace(r#""material":{"#, r#""PLANTED":{"#),
                "missing `result.material`",
            ),
            (
                ok.replace(r#""type":"session_credentials","#, r#""PLANTED":1,"#),
                "missing `result.material.type`",
            ),
            (
                ok.replace(r#""type":"session_credentials","#, r#""type":"","#),
                "missing `result.material.type`",
            ),
            (
                ok.replace(r#""type":"session_credentials","#, r#""type":null,"#),
                "missing `result.material.type`",
            ),
            (
                ok.replace(r#""access_key_id":"ASIADAEMON""#, r#""PLANTED":1"#),
                "missing `result.material.access_key_id`",
            ),
            (
                ok.replace(r#""access_key_id":"ASIADAEMON""#, r#""access_key_id":"""#),
                "missing `result.material.access_key_id`",
            ),
            (
                ok.replace(r#""secret_access_key":"secret""#, r#""PLANTED":1"#),
                "missing `result.material.secret_access_key`",
            ),
            (
                ok.replace(
                    r#""access_key_id":"ASIADAEMON""#,
                    r#""access_key_id":["PLANTED"]"#,
                ),
                "is not a string",
            ),
            (
                ok.replace(r#""expires_at":""#, r#""expires_at":"PLANTED"#),
                "`result.expires_at`",
            ),
            (
                format!(r#"{ok} {{"PLANTED":1}}"#),
                "more than one JSON value",
            ),
        ];
        for (line, reason) in cases {
            let err = parse_err(&line);
            let message = err.to_string();
            assert_eq!(Code::ProtocolError, err.code(), "{line}: {message}");
            assert!(message.contains(reason), "{line}: {message}");
            assert!(!message.contains("PLANTED"), "{line}: {message}");
            assert!(!message.contains("ASIADAEMON"), "{line}: {message}");
        }
        let err = parse_reply(b"{\"PLANTED\xff\":1}", "dev").unwrap_err();
        assert_eq!(Code::ProtocolError, err.code());
        assert!(err.to_string().contains("not valid UTF-8"), "{err}");
    }

    async fn fetch_error(behavior: Behavior) -> CredentialDaemonError {
        let daemon = FakeDaemon::start(vec![behavior]);
        let err = provider(daemon.env())
            .provide_credentials()
            .await
            .expect_err("fetch should fail");
        daemon_error(&err).clone()
    }

    #[tokio::test]
    async fn connection_closed_without_reply() {
        let err = fetch_error(Behavior::Reply(Vec::new())).await;
        assert_eq!(Code::ProtocolError, err.code());
        assert!(
            err.to_string()
                .contains("closed the connection without replying"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn reply_without_newline() {
        let err = fetch_error(Behavior::Reply(b"{\"PLANTED\":1}".to_vec())).await;
        assert_eq!(Code::ProtocolError, err.code());
        assert!(
            err.to_string().contains("reply was not newline-terminated"),
            "{err}"
        );
        assert!(!err.to_string().contains("PLANTED"), "{err}");
    }

    #[tokio::test]
    async fn bytes_after_the_newline_are_ignored() {
        let mut reply = success(&in_15_minutes()).into_bytes();
        reply.extend_from_slice(b"\nnot json at all\n");
        let daemon = FakeDaemon::start(vec![Behavior::Reply(reply)]);
        let creds = provider(daemon.env()).provide_credentials().await.unwrap();
        assert_eq!("ASIADAEMON", creds.access_key_id());
    }

    /// A valid reply of exactly `len` bytes, padded with an unknown field
    fn padded_reply(len: usize) -> String {
        let ok = success(&in_15_minutes());
        let template = ok.replace(r#""credential":"dev","#, r#""pad":"","credential":"dev","#);
        let pad = len - template.len();
        let reply = template.replace(r#""pad":"""#, &format!(r#""pad":"{}""#, "x".repeat(pad)));
        assert_eq!(len, reply.len());
        reply
    }

    #[tokio::test]
    async fn reply_size_limit() {
        let daemon = FakeDaemon::start(vec![
            reply_line(padded_reply(MAX_REPLY_BYTES)),
            reply_line(padded_reply(MAX_REPLY_BYTES + 1)),
        ]);
        let provider = provider(daemon.env());
        let creds = provider.provide_credentials().await.unwrap();
        assert_eq!("ASIADAEMON", creds.access_key_id());

        let err = CredentialDaemonProvider::builder()
            .configure(&ProviderConfig::empty().with_env(daemon.env()))
            .credential("dev")
            .build()
            .provide_credentials()
            .await
            .unwrap_err();
        let err = daemon_error(&err);
        assert_eq!(Code::ProtocolError, err.code());
        assert!(
            err.to_string().contains("reply exceeded 64000 bytes"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn call_timeout() {
        let daemon = FakeDaemon::start(vec![Behavior::Silent]);
        let err = CredentialDaemonProvider::builder()
            .configure(&ProviderConfig::empty().with_env(daemon.env()))
            .credential("dev")
            .call_timeout(Duration::from_millis(200))
            .build()
            .provide_credentials()
            .await
            .unwrap_err();
        let err = daemon_error(&err);
        assert_eq!(Code::NotRunning, err.code());
        assert!(
            err.to_string()
                .contains("did not reply within 200ms (call timeout)"),
            "{err}"
        );
        assert!(err.to_string().contains(START_HINT), "{err}");
        assert_eq!(1, daemon.requests().len());
    }

    #[tokio::test]
    async fn connect_timeout() {
        let err = connect_with_timeout(
            Path::new("/tmp/daemon.sock"),
            std::future::pending::<std::io::Result<()>>(),
            Duration::from_millis(50),
        )
        .await
        .unwrap_err();
        assert_eq!(Code::NotRunning, err.code());
        assert!(err.to_string().contains("(connect timeout)"), "{err}");
        assert!(err.to_string().contains(START_HINT), "{err}");
    }

    #[tokio::test]
    async fn missing_socket_is_not_running() {
        let dir = TempDir::new();
        let path = dir.path().join("missing.sock");
        let err = call(
            &path,
            b"{}\n",
            Duration::from_secs(1),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert_eq!(Code::NotRunning, err.code());
        assert!(err.to_string().contains(path.to_str().unwrap()), "{err}");

        let err = provider(Env::from_slice(&[(SOCKET_ENV_VAR, path.to_str().unwrap())]))
            .provide_credentials()
            .await
            .unwrap_err();
        assert!(matches!(err, CredentialsError::ProviderError(_)), "{err:?}");
        assert_eq!(Code::NotRunning, daemon_error(&err).code());
    }

    #[tokio::test]
    async fn invalid_name_is_invalid_config() {
        let daemon = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let err = CredentialDaemonProvider::builder()
            .configure(&ProviderConfig::empty().with_env(daemon.env()))
            .credential("../dev")
            .build()
            .provide_credentials()
            .await
            .unwrap_err();
        assert_eq!(Code::InvalidConfig, daemon_error(&err).code());
        assert!(daemon.requests().is_empty());
    }

    /// Binds a socket at `path`, creating its directory
    fn bind_socket(path: &Path) -> std::os::unix::net::UnixListener {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::net::UnixListener::bind(path).unwrap()
    }

    /// `$HOME/.aws/credential-daemon.sock` under `home`
    fn home_socket(home: &Path) -> PathBuf {
        home.join(".aws").join("credential-daemon.sock")
    }

    /// Makes `$HOME/.aws/credential-daemon.sock` under `home` a link to `target`
    fn link_home_socket(home: &Path, target: &Path) -> PathBuf {
        let link = home_socket(home);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, &link).unwrap();
        link
    }

    /// The env of a provider whose `HOME` is `home`, plus `vars`
    fn home_env(home: &Path, vars: &[(&str, &str)]) -> Env {
        let mut all = vec![("HOME", home.to_str().unwrap())];
        all.extend_from_slice(vars);
        Env::from_slice(&all)
    }

    async fn provider_error(env: Env) -> CredentialDaemonError {
        let err = provider(env).provide_credentials().await.unwrap_err();
        daemon_error(&err).clone()
    }

    /// Asserts `err` is the NOT_RUNNING error for no location that applies
    fn assert_no_location(err: &CredentialDaemonError) {
        assert_eq!(Code::NotRunning, err.code());
        let message = err.to_string();
        assert!(
            message.contains("`$HOME/.aws/credential-daemon.sock`"),
            "{message}"
        );
        assert!(message.contains(SOCKET_ENV_VAR), "{message}");
        assert!(
            message.contains("Install the credential daemon"),
            "{message}"
        );
        assert!(!message.contains("could not connect"), "{message}");
    }

    // Case `link`: location 2 is a link to the daemon's socket. The link's path is dialed.
    #[tokio::test]
    async fn socket_resolution_link() {
        let daemon = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let home = TempDir::new();
        let link = link_home_socket(home.path(), &daemon.socket);
        let env = home_env(home.path(), &[]);
        assert_eq!(link, resolve_socket(None, &env).unwrap());
        let creds = provider(env).provide_credentials().await.unwrap();
        assert_eq!("ASIADAEMON", creds.access_key_id());
        assert_eq!(1, daemon.requests().len());
    }

    // Case `link-is-a-socket` (`home-socket`): the daemon listens at location 2 itself.
    #[tokio::test]
    async fn socket_resolution_home_socket() {
        let home = TempDir::new();
        let socket = home_socket(home.path());
        let _listener = bind_socket(&socket);
        assert_eq!(
            socket,
            resolve_socket(None, &home_env(home.path(), &[])).unwrap()
        );
    }

    // A regular file at location 2 still applies, and the dial fails with no fall-through.
    #[tokio::test]
    async fn socket_resolution_home_regular_file() {
        let home = TempDir::new();
        let path = home_socket(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not a socket").unwrap();
        let env = home_env(home.path(), &[]);
        assert_eq!(path, resolve_socket(None, &env).unwrap());
        let err = provider_error(env).await;
        assert_eq!(Code::NotRunning, err.code());
        assert!(
            err.to_string().contains(&format!("`{}`", path.display())),
            "{err}"
        );
    }

    // Case `not-running` (`link-stale`): location 2 links to a socket nobody listens on. The
    // dial fails, the error names the link and not its target, and nothing else is tried.
    #[tokio::test]
    async fn socket_resolution_link_stale() {
        let daemon_dir = TempDir::new();
        let stale = daemon_dir.path().join("stale.sock");
        drop(bind_socket(&stale));
        assert!(stale.exists());
        let home = TempDir::new();
        let link = link_home_socket(home.path(), &stale);
        let err = provider_error(home_env(home.path(), &[])).await;
        assert_eq!(Code::NotRunning, err.code());
        let message = err.to_string();
        assert!(
            message.contains(&format!(
                "could not connect to the credential daemon at `{}`",
                link.display()
            )),
            "{message}"
        );
        assert!(message.contains(START_HINT), "{message}");
        assert!(!message.contains(stale.to_str().unwrap()), "{message}");
    }

    // Case `link-dangling`: location 2 is a link whose target is missing. The error names the
    // link and its target, and nothing is dialed.
    #[tokio::test]
    async fn socket_resolution_link_dangling() {
        let daemon_dir = TempDir::new();
        let missing = daemon_dir.path().join("missing-daemon.sock");
        let home = TempDir::new();
        let link = link_home_socket(home.path(), &missing);
        let env = home_env(home.path(), &[]);
        let err = resolve_socket(None, &env).unwrap_err();
        assert_eq!(Code::NotRunning, err.code());
        let err = provider_error(env).await;
        assert_eq!(Code::NotRunning, err.code());
        let message = err.to_string();
        assert!(
            message.contains(&format!("`{}`", link.display())),
            "{message}"
        );
        assert!(
            message.contains(&format!("`{}`", missing.display())),
            "{message}"
        );
        assert!(!message.contains("could not connect"), "{message}");
    }

    // Case `no-link`: nothing at location 2 and no env var, so nothing is dialed.
    #[tokio::test]
    async fn socket_resolution_no_link() {
        let home = TempDir::new();
        let env = home_env(home.path(), &[]);
        assert_no_location(&resolve_socket(None, &env).unwrap_err());
        assert_no_location(&provider_error(env).await);
        // `$HOME/.aws` is there, but the socket isn't
        std::fs::create_dir_all(home.path().join(".aws")).unwrap();
        assert_no_location(&resolve_socket(None, &home_env(home.path(), &[])).unwrap_err());
        // `$HOME/.aws` is a file
        let file_home = TempDir::new();
        std::fs::write(file_home.path().join(".aws"), "").unwrap();
        assert_no_location(&resolve_socket(None, &home_env(file_home.path(), &[])).unwrap_err());
    }

    // Cases `no-link-home-unset` and `no-link-home-relative`: location 2 is skipped when
    // `HOME` is unset, empty or relative, even with a socket under the relative path.
    #[tokio::test]
    async fn socket_resolution_no_link_home_unset_or_relative() {
        // a socket under a relative HOME, relative to the working directory of the test
        let cwd = std::env::current_dir().unwrap();
        let relative = PathBuf::from(format!("cd-test-home-{}", std::process::id()));
        let _relative_home = TempDir(cwd.join(&relative));
        // bound by its relative path, which keeps it short
        let _listener = bind_socket(&home_socket(&relative));
        let relative_home = relative.to_str().unwrap();
        for vars in [
            vec![],
            vec![("HOME", "")],
            vec![("HOME", "relative/home")],
            vec![("HOME", relative_home)],
        ] {
            assert_no_location(&resolve_socket(None, &Env::from_slice(&vars)).unwrap_err());
            assert_no_location(&provider_error(Env::from_slice(&vars)).await);
        }
    }

    // Case `env`: an absolute env var wins over location 2, whether or not anything is there.
    #[tokio::test]
    async fn socket_resolution_env_var() {
        let daemon = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let home = TempDir::new();
        let link = link_home_socket(home.path(), &daemon.socket);
        assert_eq!(
            PathBuf::from("/somewhere/daemon.sock"),
            resolve_socket(
                None,
                &home_env(home.path(), &[(SOCKET_ENV_VAR, "/somewhere/daemon.sock")])
            )
            .unwrap()
        );
        // a relative or empty env var counts as unset
        for value in ["relative/daemon.sock", ""] {
            assert_eq!(
                link,
                resolve_socket(None, &home_env(home.path(), &[(SOCKET_ENV_VAR, value)])).unwrap()
            );
            assert_no_location(
                &resolve_socket(None, &Env::from_slice(&[(SOCKET_ENV_VAR, value)])).unwrap_err(),
            );
        }
    }

    // Case `env-file`: the env var names a file that isn't a socket. It is dialed, the error
    // names it, and location 2 is not tried.
    #[tokio::test]
    async fn socket_resolution_env_file() {
        let daemon = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let home = TempDir::new();
        link_home_socket(home.path(), &daemon.socket);
        let file = home.path().join("env-file.sock");
        std::fs::write(&file, "not a socket").unwrap();
        let err = provider_error(home_env(
            home.path(),
            &[(SOCKET_ENV_VAR, file.to_str().unwrap())],
        ))
        .await;
        assert_eq!(Code::NotRunning, err.code());
        assert!(
            err.to_string().contains(&format!("`{}`", file.display())),
            "{err}"
        );
        assert!(daemon.requests().is_empty());
    }

    fn socket_path_provider(socket_path: &Path, env: Env) -> CredentialDaemonProvider {
        CredentialDaemonProvider::builder()
            .configure(&ProviderConfig::empty().with_env(env))
            .credential("dev")
            .socket_path(socket_path)
            .build()
    }

    // The socket path setting wins over the env var and location 3.
    #[tokio::test]
    async fn socket_resolution_setting_wins() {
        let setting = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let env_daemon = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let home = TempDir::new();
        link_home_socket(home.path(), &env_daemon.socket);
        let env = home_env(
            home.path(),
            &[(SOCKET_ENV_VAR, env_daemon.socket.to_str().unwrap())],
        );
        assert_eq!(
            setting.socket,
            resolve_socket(Some(&setting.socket), &env).unwrap()
        );
        assert_eq!(
            setting.socket,
            resolve_socket(Some(&setting.socket), &home_env(home.path(), &[])).unwrap()
        );
        socket_path_provider(&setting.socket, env)
            .provide_credentials()
            .await
            .unwrap();
        assert_eq!(1, setting.requests().len());
        assert!(env_daemon.requests().is_empty());
    }

    // The setting names a path with nothing listening: NOT_RUNNING naming it, and neither the
    // env var nor location 3 is tried.
    #[tokio::test]
    async fn socket_resolution_setting_not_running_no_fallback() {
        let env_daemon = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let home = TempDir::new();
        link_home_socket(home.path(), &env_daemon.socket);
        let missing = home.path().join("missing.sock");
        let env = home_env(
            home.path(),
            &[(SOCKET_ENV_VAR, env_daemon.socket.to_str().unwrap())],
        );
        let err = socket_path_provider(&missing, env)
            .provide_credentials()
            .await
            .unwrap_err();
        let err = daemon_error(&err);
        assert_eq!(Code::NotRunning, err.code());
        assert!(
            err.to_string()
                .contains(&format!("`{}`", missing.display())),
            "{err}"
        );
        assert!(env_daemon.requests().is_empty());
    }

    // An empty or relative setting counts as unset: the env var is next, then location 3.
    #[tokio::test]
    async fn socket_resolution_setting_empty_or_relative() {
        let daemon = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let home = TempDir::new();
        let link = link_home_socket(home.path(), &daemon.socket);
        for value in ["", "relative/daemon.sock"] {
            let setting = Path::new(value);
            assert_eq!(
                PathBuf::from("/somewhere/daemon.sock"),
                resolve_socket(
                    Some(setting),
                    &home_env(home.path(), &[(SOCKET_ENV_VAR, "/somewhere/daemon.sock")])
                )
                .unwrap()
            );
            assert_eq!(
                link,
                resolve_socket(Some(setting), &home_env(home.path(), &[])).unwrap()
            );
            assert_no_location(&resolve_socket(Some(setting), &Env::from_slice(&[])).unwrap_err());
            socket_path_provider(setting, daemon.env())
                .provide_credentials()
                .await
                .unwrap();
        }
        assert_eq!(2, daemon.requests().len());
    }

    #[tokio::test]
    async fn socket_is_resolved_on_every_fetch() {
        let first = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let second = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let env = Env::from_slice(&[(SOCKET_ENV_VAR, first.socket.to_str().unwrap())]);
        let provider = provider(env);
        provider.provide_credentials().await.unwrap();
        // replace the first daemon's socket with a link to the second one
        std::fs::remove_file(&first.socket).unwrap();
        std::os::unix::fs::symlink(&second.socket, &first.socket).unwrap();
        provider.provide_credentials().await.unwrap();
        assert_eq!(1, first.requests().len());
        assert_eq!(1, second.requests().len());
    }

    /// A credential daemon provider behind the SDK's default identity cache for AWS clients
    /// (`StaticStabilityCache`), with a manual clock.
    struct Cached {
        cache: SharedIdentityCache,
        resolver: SharedIdentityResolver,
        components: RuntimeComponents,
        time_source: ManualTimeSource,
    }

    impl Cached {
        fn new(daemon: &FakeDaemon) -> Self {
            let time_source = ManualTimeSource::new(SystemTime::now());
            let provider = CredentialDaemonProvider::builder()
                .configure(&ProviderConfig::empty().with_env(daemon.env()))
                .credential("dev")
                .build();
            let components = RuntimeComponentsBuilder::for_tests()
                .with_time_source(Some(time_source.clone()))
                .with_sleep_impl(Some(TokioSleep::new()))
                .build()
                .unwrap();
            Self {
                cache: StaticStabilityCache::builder().build(),
                resolver: SharedIdentityResolver::new(SharedCredentialsProvider::new(provider)),
                components,
                time_source,
            }
        }

        async fn resolve_identity(&self) -> Result<Identity, BoxError> {
            self.cache
                .resolve_cached_identity(
                    self.resolver.clone(),
                    &self.components,
                    &ConfigBag::base(),
                )
                .await
        }

        async fn resolve(&self) -> Result<Credentials, BoxError> {
            let identity = self.resolve_identity().await?;
            Ok(identity.data::<Credentials>().unwrap().clone())
        }

        /// A service rejected `identity`.
        fn invalidate(&self, identity: &Identity) {
            self.cache
                .invalidate(identity, &self.components, &ConfigBag::base());
        }
    }

    fn success_with_key(access_key_id: &str, expires_at: &str) -> String {
        success(expires_at).replace("ASIADAEMON", access_key_id)
    }

    /// True if a `CredentialsError::NonRecoverable` is anywhere in the source chain of `err`
    fn non_recoverable(err: &(dyn Error + 'static)) -> bool {
        let mut source = Some(err);
        while let Some(err) = source {
            if err
                .downcast_ref::<CredentialsError>()
                .is_some_and(CredentialsError::is_non_recoverable)
            {
                return true;
            }
            source = err.source();
        }
        false
    }

    /// The credential daemon code in the source chain of `err`
    fn daemon_code(err: &(dyn Error + 'static)) -> Option<Code> {
        let mut source = Some(err);
        while let Some(err) = source {
            if let Some(daemon_error) = err.downcast_ref::<CredentialDaemonError>() {
                return Some(daemon_error.code());
            }
            source = err.source();
        }
        None
    }

    #[tokio::test]
    async fn credentials_are_eligible_for_static_stability() {
        let daemon = FakeDaemon::start(vec![reply_line(success(&in_15_minutes()))]);
        let creds = provider(daemon.env()).provide_credentials().await.unwrap();
        assert!(creds.get_property::<StaticStabilityEligible>().is_some());
    }

    #[tokio::test]
    async fn non_recoverable_errors() {
        let replies = [
            (
                error_reply(r#","data":{"code":"REAUTH_REQUIRED"}"#),
                Code::ReauthRequired,
            ),
            (
                error_reply(r#","data":{"code":"CREDENTIAL_NOT_FOUND"}"#),
                Code::CredentialNotFound,
            ),
            (
                success(&in_15_minutes()).replace("session_credentials", "bearer"),
                Code::UnsupportedMaterial,
            ),
        ];
        for (reply, code) in replies {
            let daemon = FakeDaemon::start(vec![reply_line(reply)]);
            let err = provider(daemon.env())
                .provide_credentials()
                .await
                .unwrap_err();
            assert!(err.is_non_recoverable(), "{code}: {err:?}");
            assert_eq!(code, daemon_error(&err).code());
        }
        let err = CredentialDaemonProvider::builder()
            .credential(".bad")
            .build()
            .provide_credentials()
            .await
            .unwrap_err();
        assert!(err.is_non_recoverable(), "{err:?}");
        assert_eq!(Code::InvalidConfig, daemon_error(&err).code());
    }

    #[tokio::test]
    async fn recoverable_errors() {
        let daemon = FakeDaemon::start(vec![
            reply_line("not json"),
            reply_line(error_reply(r#","data":{"code":"FOO"}"#)),
        ]);
        let provider = provider(daemon.env());
        for code in [Code::ProtocolError, Code::RequestRejected] {
            let err = provider.provide_credentials().await.unwrap_err();
            assert!(!err.is_non_recoverable(), "{code}: {err:?}");
            assert_eq!(code, daemon_error(&err).code());
        }
        std::fs::remove_file(&daemon.socket).unwrap();
        let err = provider.provide_credentials().await.unwrap_err();
        assert!(!err.is_non_recoverable(), "{err:?}");
        assert_eq!(Code::NotRunning, daemon_error(&err).code());
    }

    #[tokio::test]
    async fn recoverable_refresh_error_keeps_cached_credentials() {
        // expires within the mandatory window, so the next call refreshes
        let expires_at = SystemTime::now() + Duration::from_secs(30);
        let daemon = FakeDaemon::start(vec![
            reply_line(success(&rfc3339(expires_at))),
            reply_line("not json"),
        ]);
        let cached = Cached::new(&daemon);
        let first = cached.resolve().await.unwrap();
        let next = cached.resolve().await.unwrap();
        assert_eq!(2, daemon.requests().len());
        assert_eq!(first, next);
    }

    #[tokio::test]
    async fn non_recoverable_refresh_error_is_returned() {
        let expires_at = SystemTime::now() + Duration::from_secs(30);
        let daemon = FakeDaemon::start(vec![
            reply_line(success(&rfc3339(expires_at))),
            reply_line(error_reply(r#","data":{"code":"REAUTH_REQUIRED"}"#)),
        ]);
        let cached = Cached::new(&daemon);
        cached.resolve().await.unwrap();
        let err = cached.resolve().await.unwrap_err();
        assert!(non_recoverable(err.as_ref()), "{err:?}");
        assert_eq!(Some(Code::ReauthRequired), daemon_code(err.as_ref()));
        // the error is cached for a short time, without another call to the daemon
        cached.resolve().await.unwrap_err();
        assert_eq!(2, daemon.requests().len());
    }

    // expiry-past
    #[tokio::test]
    async fn expiry_past_is_returned_as_received() {
        let expires_at = SystemTime::now() - Duration::from_secs(3600);
        let daemon = FakeDaemon::start(vec![reply_line(success(&rfc3339(expires_at)))]);
        let creds = provider(daemon.env()).provide_credentials().await.unwrap();
        assert_eq!("ASIADAEMON", creds.access_key_id());
        assert_eq!(
            DateTime::from(expires_at).secs(),
            DateTime::from(creds.expiry().unwrap()).secs()
        );
    }

    // invalidated-refreshes
    #[tokio::test]
    async fn invalidated_refreshes() {
        let daemon = FakeDaemon::start(vec![
            reply_line(success_with_key("ASIAREJECTED", &in_15_minutes())),
            reply_line(success(&in_15_minutes())),
        ]);
        let cached = Cached::new(&daemon);
        let rejected = cached.resolve_identity().await.unwrap();
        cached.invalidate(&rejected);
        let next = cached.resolve().await.unwrap();
        assert_eq!(2, daemon.requests().len());
        assert_eq!("ASIADAEMON", next.access_key_id());
    }

    // invalidated-same-key
    #[tokio::test]
    async fn invalidated_same_key() {
        let daemon = FakeDaemon::start(vec![
            reply_line(success_with_key("ASIAREJECTED", &in_15_minutes())),
            reply_line(success_with_key("ASIAREJECTED", &in_15_minutes())),
            reply_line(success(&in_15_minutes())),
        ]);
        let cached = Cached::new(&daemon);
        let rejected = cached.resolve_identity().await.unwrap();
        cached.invalidate(&rejected);
        // the daemon returns the rejected key again: a recoverable refresh failure, so the cache
        // returns the credentials it holds, and backs off
        let next = cached.resolve().await.unwrap();
        assert_eq!(2, daemon.requests().len());
        assert_eq!("ASIAREJECTED", next.access_key_id());
        cached.time_source.advance(Duration::from_secs(30));
        cached.resolve().await.unwrap();
        assert_eq!(2, daemon.requests().len(), "backed off");
        // after the backoff, the cache calls the daemon again
        cached.time_source.advance(Duration::from_secs(600));
        let next = cached.resolve().await.unwrap();
        assert_eq!(3, daemon.requests().len());
        assert_eq!("ASIADAEMON", next.access_key_id());
    }

    /// The modeled credential refresh test suite, run with the credential daemon as the source.
    ///
    /// The suite's responses map to the daemon as follows: credentials are a reply with that
    /// access key ID and expiry, `staleCredentials` is a reply whose `expires_at` is in the past, `error`
    /// is NOT_RUNNING (nothing listens at the socket path), and `nonRecoverableError` is each
    /// non-recoverable error a daemon reply can cause: REAUTH_REQUIRED, CREDENTIAL_NOT_FOUND and
    /// UNSUPPORTED_MATERIAL.
    mod refresh_suite {
        use super::*;
        use aws_credential_types::provider::future;
        use aws_smithy_async::test_util::tick_advance_sleep::tick_advance_time_and_sleep;
        use aws_smithy_async::time::TimeSource;
        use serde::Deserialize;

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Scenario {
            id: String,
            documentation: String,
            given: Given,
            steps: Vec<Step>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Given {
            cached_credentials: String,
            access_key_id: Option<String>,
            configured_advisory_window_seconds: Option<u64>,
            refresh_backoff_seconds: Option<u64>,
        }

        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
        enum Step {
            #[serde(rename_all = "camelCase")]
            GetCredentials {
                response: Option<String>,
                lifetime_seconds: Option<u64>,
                documentation: Option<String>,
                expected: Expected,
            },
            #[serde(rename_all = "camelCase")]
            Invalidate {
                rejected_access_key_id: String,
            },
            AdvanceTime {
                seconds: u64,
            },
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Expected {
            result: String,
            source_contacted: bool,
            rate_limited: bool,
            advisory_window_seconds: Option<u64>,
        }

        const SUITE: &str =
            include_str!("../../aws-runtime/test-data/credential-refresh-tests.json");
        // Seed lifetime 60 minutes: advisory at 2700, mandatory at 3540, expiry at 3600.
        const SEED_LIFE: u64 = 3600;

        /// The non-recoverable errors a daemon reply can cause
        #[derive(Clone, Copy, Debug)]
        enum NonRecoverable {
            ReauthRequired,
            CredentialNotFound,
            UnsupportedMaterial,
        }

        impl NonRecoverable {
            fn reply(self) -> String {
                match self {
                    Self::ReauthRequired => error_reply(r#","data":{"code":"REAUTH_REQUIRED"}"#),
                    Self::CredentialNotFound => {
                        error_reply(r#","data":{"code":"CREDENTIAL_NOT_FOUND"}"#)
                    }
                    Self::UnsupportedMaterial => {
                        reply_with(1, epoch(SEED_LIFE)).replace("session_credentials", "bearer")
                    }
                }
            }

            fn code(self) -> Code {
                match self {
                    Self::ReauthRequired => Code::ReauthRequired,
                    Self::CredentialNotFound => Code::CredentialNotFound,
                    Self::UnsupportedMaterial => Code::UnsupportedMaterial,
                }
            }
        }

        fn epoch(secs: u64) -> SystemTime {
            UNIX_EPOCH + Duration::from_secs(secs)
        }

        /// A reply with access key ID `AKID-<id>`, so two replies with the same id share a key
        fn reply_with(id: u32, expires_at: SystemTime) -> String {
            success_with_key(&format!("AKID-{id}"), &rfc3339(expires_at))
        }

        fn id_of(identity: &Identity) -> u32 {
            identity
                .data::<Credentials>()
                .and_then(|creds| creds.access_key_id().strip_prefix("AKID-"))
                .and_then(|id| id.parse().ok())
                .expect("a test identity")
        }

        /// Counts the calls to the provider, including those that fail without reaching the daemon
        #[derive(Debug)]
        struct Counting {
            provider: CredentialDaemonProvider,
            calls: Arc<AtomicUsize>,
        }

        impl ProvideCredentials for Counting {
            fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
            where
                Self: 'a,
            {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.provider.provide_credentials()
            }
        }

        async fn run_scenario(s: &Scenario, non_recoverable_kind: NonRecoverable) {
            let doc = format!("{} ({}) [{non_recoverable_kind:?}]", s.id, s.documentation);
            let doc = doc.as_str();
            let seeded = s.given.cached_credentials != "none";
            let start = match s.given.cached_credentials.as_str() {
                "valid" => 1000,
                "advisory" => 3000,
                "mandatory" => 3550,
                "expired" => 3700,
                "none" => 0,
                other => panic!("{doc}: unknown cachedCredentials {other:?}"),
            };

            // Script the daemon's replies in order. `step_ids` holds the id of the credentials
            // each step's reply returns, and `unreachable` the steps where the daemon is not
            // running.
            let mut replies = Vec::new();
            if seeded {
                replies.push(reply_line(reply_with(1, epoch(SEED_LIFE))));
            }
            let mut next_id = 1u32;
            let mut last_fresh_id = 1u32;
            let mut step_ids = Vec::new();
            let mut unreachable = Vec::new();
            let mut clk = start;
            for step in &s.steps {
                let mut step_id = None;
                let mut down = false;
                match step {
                    Step::AdvanceTime { seconds } => clk += seconds,
                    Step::GetCredentials {
                        response,
                        lifetime_seconds,
                        ..
                    } => match response.as_deref() {
                        Some("freshCredentials") => {
                            next_id += 1;
                            step_id = Some(next_id);
                            last_fresh_id = next_id;
                            let life = lifetime_seconds.unwrap_or(SEED_LIFE);
                            replies.push(reply_line(reply_with(next_id, epoch(clk + life))));
                        }
                        Some("sameCredentials") => {
                            let life = lifetime_seconds.unwrap_or(SEED_LIFE);
                            replies.push(reply_line(reply_with(last_fresh_id, epoch(clk + life))));
                        }
                        Some("staleCredentials") => {
                            next_id += 1;
                            step_id = Some(next_id);
                            replies.push(reply_line(reply_with(
                                next_id,
                                epoch(clk.saturating_sub(1)),
                            )));
                        }
                        Some("error") => down = true,
                        Some("nonRecoverableError") => {
                            replies.push(reply_line(non_recoverable_kind.reply()))
                        }
                        Some(other) => panic!("{doc}: unknown response {other:?}"),
                        None => {}
                    },
                    Step::Invalidate { .. } => {}
                }
                step_ids.push(step_id);
                unreachable.push(down);
            }
            // a reply for any unexpected extra call, which then fails the scenario
            replies.push(reply_line(reply_with(9999, epoch(clk + SEED_LIFE))));
            let daemon = FakeDaemon::start(replies);
            let away = daemon.socket.with_extension("away");

            let (time, sleep) = tick_advance_time_and_sleep();
            let components = RuntimeComponentsBuilder::for_tests()
                .with_time_source(Some(time.clone()))
                .with_sleep_impl(Some(sleep))
                .build()
                .unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let resolver = SharedIdentityResolver::new(SharedCredentialsProvider::new(Counting {
                provider: provider(daemon.env()),
                calls: calls.clone(),
            }));
            let cache = StaticStabilityCache::for_tests(
                s.given.refresh_backoff_seconds.map(Duration::from_secs),
                s.given
                    .configured_advisory_window_seconds
                    .map(Duration::from_secs),
            );
            let cfg = ConfigBag::base();
            let get = || cache.resolve_cached_identity(resolver.clone(), &components, &cfg);

            let mut cached_id = 1u32;
            let mut served: Option<Identity> = None;
            if seeded {
                served = Some(get().await.expect("seed fetch"));
                time.tick(Duration::from_secs(start)).await;
            }

            for ((step, step_id), down) in s.steps.iter().zip(&step_ids).zip(&unreachable) {
                match step {
                    Step::AdvanceTime { seconds } => {
                        time.tick(Duration::from_secs(*seconds)).await;
                    }
                    Step::Invalidate {
                        rejected_access_key_id,
                    } => {
                        // The cache holds AKID-1 for any given key. A rejection of the given key
                        // invalidates the served identity; a rejection of any other key uses
                        // AKID-999, which the cache doesn't hold.
                        if s.given.access_key_id.as_deref() == Some(rejected_access_key_id.as_str())
                        {
                            cache.invalidate(served.as_ref().expect("served"), &components, &cfg);
                        } else {
                            let other = Credentials::new("AKID-999", "s", None, None, "test");
                            cache.invalidate(&Identity::from(other), &components, &cfg);
                        }
                    }
                    Step::GetCredentials {
                        expected,
                        documentation,
                        ..
                    } => {
                        let doc = match documentation {
                            Some(d) => format!("{doc} / {d}"),
                            None => doc.to_string(),
                        };
                        let doc = doc.as_str();
                        let limited = cache.rate_limited(time.now());
                        if *down {
                            std::fs::rename(&daemon.socket, &away).unwrap();
                        }
                        let before = calls.load(Ordering::SeqCst);
                        let r = get().await;
                        let contacted = calls.load(Ordering::SeqCst) > before;
                        if *down {
                            std::fs::rename(&away, &daemon.socket).unwrap();
                        }
                        assert_eq!(
                            contacted, expected.source_contacted,
                            "{doc}: sourceContacted"
                        );
                        assert_eq!(limited, expected.rate_limited, "{doc}: rateLimited");
                        match expected.result.as_str() {
                            "cachedCredentials" => {
                                let got = r.expect("cachedCredentials");
                                assert_eq!(id_of(&got), cached_id, "{doc}: cached id");
                                served = Some(got);
                            }
                            "newCredentials" => {
                                let got = r.expect("newCredentials");
                                cached_id = step_id.unwrap_or_else(|| {
                                    panic!("{doc}: newCredentials needs a response")
                                });
                                assert_eq!(id_of(&got), cached_id, "{doc}: new id");
                                served = Some(got);
                            }
                            "noCredentialsError" => {
                                let err = r.expect_err("noCredentialsError");
                                assert!(!non_recoverable(err.as_ref()), "{doc}: {err:?}");
                                assert_eq!(
                                    Some(Code::NotRunning),
                                    daemon_code(err.as_ref()),
                                    "{doc}"
                                );
                            }
                            "nonRecoverableError" => {
                                let err = r.expect_err("nonRecoverableError");
                                assert!(non_recoverable(err.as_ref()), "{doc}: {err:?}");
                                assert_eq!(
                                    Some(non_recoverable_kind.code()),
                                    daemon_code(err.as_ref()),
                                    "{doc}"
                                );
                            }
                            other => panic!("{doc}: unknown result {other:?}"),
                        }
                        if let Some(w) = expected.advisory_window_seconds {
                            assert_eq!(
                                cache.advisory_window(),
                                Some(Duration::from_secs(w)),
                                "{doc}: advisoryWindowSeconds"
                            );
                        }
                    }
                }
            }
        }

        #[tokio::test]
        async fn credential_refresh_suite() {
            let mut runs = 0;
            let mut failed = Vec::new();
            for kind in [
                NonRecoverable::ReauthRequired,
                NonRecoverable::CredentialNotFound,
                NonRecoverable::UnsupportedMaterial,
            ] {
                let scenarios: Vec<Scenario> =
                    serde_json::from_str(SUITE).expect("valid suite json");
                assert_eq!(scenarios.len(), 26, "expected the full modeled suite");
                for s in scenarios {
                    let id = format!("{} [{kind:?}]", s.id);
                    runs += 1;
                    // a task of its own, so that one failing scenario doesn't hide the others
                    if tokio::spawn(async move { run_scenario(&s, kind).await })
                        .await
                        .is_err()
                    {
                        failed.push(id);
                    }
                }
            }
            assert!(
                failed.is_empty(),
                "{} of {runs} scenario runs failed: {failed:#?}",
                failed.len()
            );
        }
    }
}
