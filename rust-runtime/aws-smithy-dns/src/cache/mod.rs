/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

/*!
Module that implements a DNS resolver that uses a shared cache to distribute addresses to resolution
requests via a round-robin IP distribution scheme.  This resolver can be shared across a transfer
manager's runtime threads, multiple SDK clients, etc...  In general, the cache is used to complete
resolution requests quickly, while background resolves keep the cache fresh.

### Detailed Resolution Rules (on a per-name basis):
1. Start a background resolve if there is no background resolve in progress and either
   1. this is the first request, or
   1. enough time has passed since the last background resolve
1. If the cache has at least one address, complete the request with the "least-used"
   address and return.
1. If there is not a background resolve in progress, fail the request and return.
1. Queue the request so that the pending background resolve result will complete it.

When a background resolution completes successfully, the resolved addresses are applied to the
cache, and any pending requests are completed with valid addresses.

When a background resolution completes unsuccessfully, all pending requests are completed with
an error.

### Additional Behavior

* For a given name, regardless of the number of pending resolution requests, at most one (background)
  resolve will be in flight at a time.
* If no requests have been made for a given name across a configurable
  [inactivity period](ResolverConfigBuilder::with_resolution_inactivity_period), all state related
  to that name (cached IPs plus passive/background resolution) will be dropped by the resolver.
* By default, the caching resolver will conditionally perform "passive resolution" attempts at a
  frequency tied to the [refresh delay](ResolverConfigBuilder::with_refresh_delay) it was configured
  with.  A passive resolution only takes place if no background resolution has taken place in the
  previous [refresh delay](ResolverConfigBuilder::with_refresh_delay) interval.
  This behavior can be disabled with
  [ResolverConfigBuilder::with_passive_resolution](ResolverConfigBuilder::with_use_passive_resolution)
* Addresses are removed (by TTL) on a lazy basis only after a background resolve completes
  successfully.  This means that in the event of an outage, the cache stays frozen and
  addresses continue to be served in spite of expiration, which is preferable to failing with
  an empty cache.
* Unless configured otherwise (via `with_address_types`), the resolver will attempt to complete each request
  with both an ipv4 and ipv6 address, if available.  This allows clients to support the ["happy
  eyeballs" v1 RFC](https://www.rfc-editor.org/info/rfc6555/).
* This resolver also supports a feedback mechanism where addresses can be marked as (temporarily
  or permanently) unhealthy due to external events.
  An unhealthy address will not be used to complete a resolution request unless there are no
  known healthy addresses.  An address can become unhealthy due to network or protocol errors.
  A socket timeout might cause an address to become
  unhealthy for a significant period of time (maybe that host is under extreme load).  An SNI
  failure might cause an address to become permanently banned (the host has moved out of a front
  end fleet and belongs to something else entirely).  Unhealthy addresses can be restored
  to a healthy status with the passage of enough time.  Address health/unhealth is an experimental,
  in-progress feature.

 */

mod sra;

use aws_smithy_runtime_api::client::dns::*;
use std::fmt::{Debug, Formatter};
use std::net::ToSocketAddrs;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

/// Default duration an address will stay in the cache.  Re-resolves that get the same address
/// will extend an addresses TTL by this duration.  Can be overridden by a setting in the resolver
/// configuration.
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(60);

/// The minimum amount of time that needs to elapse between resolves on a given name before
/// a new background resolver can be dispatched.  Can be overridden by a setting in the resolver
/// configuration.
pub const DEFAULT_REFRESH_DELAY: Duration = Duration::from_secs(6);

/// The maximum amount of time a background resolution is allowed to run before the caching
/// resolver fails the attempt.  Can be overridden by a setting in the resolver
/// configuration.
pub const DEFAULT_BACKGROUND_RESOLUTION_TIMEOUT: Duration = Duration::from_secs(10);

/// The time interval which, if it passes with no resolution requests for a given name, causes
/// the resolver to drop all state associated with that name, clearing the cache and halting
/// any passive resolve attempts.  Can be overridden by a setting in the resolver
/// configuration.
pub const DEFAULT_RESOLUTION_INACTIVITY_PERIOD: Duration = Duration::from_secs(120);

/// Determines what kind of addresses resolution should return.   The default is to return both
/// IPv4 and IPv6 addresses.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NameResolutionAddressTypes {
    /// Resolution should return one ipv4 and ipv6 address, if they exist
    #[default]
    All,

    /// Resolution should only return ipv4 addresses
    IpV4,

    /// Resolution should only return ipv6 addresses
    IpV6,
}

// it's useful to be able to override the resolver's notion of elapsed time when testing
type ClockFn = Arc<dyn Fn() -> Instant + Send + Sync>;

/// All configuration options for a caching DNS resolver
pub struct ResolverConfig {
    background_resolver: Option<SharedDnsResolver>,
    runtime: Option<tokio::runtime::Handle>,
    background_resolution_timeout: Duration,
    address_types: NameResolutionAddressTypes,
    resolution_ttl: Duration,
    refresh_delay: Duration,
    resolution_inactivity_period: Duration,
    use_passive_resolution: bool,
    clock: ClockFn,
}

impl Debug for ResolverConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut formatter = f.debug_struct("SraResolverConfig");
        formatter.field("background_resolver", &self.background_resolver);
        formatter.field("runtime", &self.runtime);
        formatter.field(
            "background_resolution_timeout",
            &self.background_resolution_timeout,
        );
        formatter.field("address_types", &self.address_types);
        formatter.field("resolution_ttl", &self.resolution_ttl);
        formatter.field("refresh_delay", &self.refresh_delay);
        formatter.field(
            "resolution_inactivity_period",
            &self.resolution_inactivity_period,
        );
        formatter.field("use_passive_resolution", &self.use_passive_resolution);
        formatter.finish()
    }
}

impl Default for ResolverConfig {
    fn default() -> Self {
        Self {
            background_resolver: None,
            runtime: None,
            background_resolution_timeout: DEFAULT_BACKGROUND_RESOLUTION_TIMEOUT,
            address_types: NameResolutionAddressTypes::default(),
            resolution_ttl: DEFAULT_CACHE_TTL,
            refresh_delay: DEFAULT_REFRESH_DELAY,
            resolution_inactivity_period: DEFAULT_RESOLUTION_INACTIVITY_PERIOD,
            use_passive_resolution: true,
            #[allow(clippy::disallowed_methods)] // we're currently in a no-wasm module, so this is ok
            clock: Arc::new(Instant::now),
        }
    }
}

impl ResolverConfig {
    /// Creates a new caching resolver configuration builder instance
    pub fn builder() -> ResolverConfigBuilder {
        ResolverConfigBuilder {
            config: ResolverConfig::default(),
        }
    }
    pub(crate) fn background_resolver(&self) -> Option<SharedDnsResolver> {
        self.background_resolver.clone()
    }

    pub(crate) fn runtime(&self) -> Option<tokio::runtime::Handle> {
        self.runtime.clone()
    }

    pub(crate) fn background_resolution_timeout(&self) -> Duration {
        self.background_resolution_timeout
    }

    pub(crate) fn address_types(&self) -> NameResolutionAddressTypes {
        self.address_types
    }

    pub(crate) fn resolution_ttl(&self) -> Duration {
        self.resolution_ttl
    }

    pub(crate) fn refresh_delay(&self) -> Duration {
        self.refresh_delay
    }

    pub(crate) fn resolution_inactivity_period(&self) -> Duration {
        self.resolution_inactivity_period
    }

    pub(crate) fn use_passive_resolution(&self) -> bool {
        self.use_passive_resolution
    }

    pub(crate) fn clock(&self) -> &ClockFn {
        &self.clock
    }
}

/// Builder type for caching resolver configuration instances
#[derive(Debug)]
pub struct ResolverConfigBuilder {
    config: ResolverConfig,
}

impl ResolverConfigBuilder {
    /// Configures the resolver that will perform name resolution in the background to populate the address cache.
    /// If not specified, a resolver that runs get_addrinfo in a background thread will be used.
    pub fn with_background_resolver(mut self, resolver: SharedDnsResolver) -> Self {
        self.config.background_resolver = Some(resolver);
        self
    }

    /// Configures the runtime that will execute our recurrent async operation processing task as well as
    /// name resolution lookups.
    /// If a runtime is not specified, a minimal runtime will be created.
    pub fn with_runtime(mut self, runtime: tokio::runtime::Handle) -> Self {
        self.config.runtime = Some(runtime);
        self
    }

    /// Configures a timeout for background resolution attempts.  If the internal resolver
    /// does not complete a resolve in this duration, then the attempt is failed.  If not
    /// specified, then [DEFAULT_BACKGROUND_RESOLUTION_TIMEOUT] is used as a timeout.
    pub fn with_background_resolution_timeout(mut self, timeout: Duration) -> Self {
        self.config.background_resolution_timeout = timeout;
        self
    }

    /// Configures what kind of addresses resolution should return.
    /// Useful when you know a given address type will fail on the local network configuration.
    /// By default, both v4 and v6 addresses are resolved.
    pub fn with_address_types(mut self, address_types: NameResolutionAddressTypes) -> Self {
        self.config.address_types = address_types;
        self
    }

    /// Configures the time-to-live for each resolved address.  Re-resolves that hit the same
    /// address will extend the address's lifetime appropriately.  If not specified, defaults
    /// to [DEFAULT_CACHE_TTL]
    pub fn with_resolution_ttl(mut self, ttl: Duration) -> Self {
        self.config.resolution_ttl = ttl;
        self
    }

    /// Configures the per-name delay between invocations of the background resolver.  If not specified,
    /// defaults to [DEFAULT_REFRESH_DELAY]
    pub fn with_refresh_delay(mut self, refresh_delay: Duration) -> Self {
        self.config.refresh_delay = refresh_delay;
        self
    }

    /// Configures the time interval which, if it passes with no resolution requests for a given name, causes
    /// the resolver to drop all state associated with that name, clearing the cache and halting
    /// any passive resolve attempts.  If not specified, defaults to [DEFAULT_RESOLUTION_INACTIVITY_PERIOD]
    pub fn with_resolution_inactivity_period(
        mut self,
        resolution_inactivity_period: Duration,
    ) -> Self {
        self.config.resolution_inactivity_period = resolution_inactivity_period;
        self
    }

    /// Configures whether or not the resolver should use passive resolution (periodic background
    /// resolves to refresh the cache even when no active requests for that name are taking place).
    /// Defaults to true.
    pub fn with_use_passive_resolution(mut self, use_passive_resolution: bool) -> Self {
        self.config.use_passive_resolution = use_passive_resolution;
        self
    }

    /// Configures the clock function to use when computing time stamps
    #[cfg(test)]
    pub(crate) fn with_clock(mut self, clock: ClockFn) -> Self {
        self.config.clock = clock.clone();
        self
    }

    /// Creates a new configuration instance for caching resolvers
    pub fn build(self) -> ResolverConfig {
        self.config
    }
}

/// Type signature for a resolution request's completion callback
pub(crate) type ResolutionCompletionFn = Box<dyn FnOnce(ResolveDnsResult) + Send + Sync>;

/// Internal resolve request type.  Needs to be public so that caching resolver variants can
/// be implemented externally.
pub(crate) struct ResolveRequestInternal {
    pub(crate) request: ResolveRequest,

    pub(crate) completion_callback: ResolutionCompletionFn,
}

impl ResolveRequestInternal {
    /// The name resolution request
    pub(crate) fn request(&self) -> &ResolveRequest {
        &self.request
    }

    /// Function that will complete the resolution request's user-facing future
    pub(crate) fn completion_callback(self) -> ResolutionCompletionFn {
        self.completion_callback
    }
}

impl std::fmt::Debug for ResolveRequestInternal {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        self.request.fmt(f)
    }
}

/// The result of a name resolution lookup attempt
#[derive(Debug)]
pub(crate) struct ResolveResult {
    pub(crate) request: ResolveRequest,
    pub(crate) result: ResolveDnsResult,
}

impl ResolveResult {
    pub(crate) fn request(&self) -> &ResolveRequest {
        &self.request
    }

    /// The result of looking up the host name
    pub(crate) fn result(&self) -> &ResolveDnsResult {
        &self.result
    }

    #[cfg(test)]
    /// Creates a new builder for a ResolveResult instance
    pub(crate) fn builder(
        request: ResolveRequest,
        result: ResolveDnsResult,
    ) -> ResolveResultBuilder {
        ResolveResultBuilder::new(request, result)
    }
}

/// Builder type for ResolveResult values
pub(crate) struct ResolveResultBuilder {
    pub(crate) result: ResolveResult,
}

impl ResolveResultBuilder {
    pub(crate) fn new(request: ResolveRequest, result: ResolveDnsResult) -> ResolveResultBuilder {
        ResolveResultBuilder {
            result: ResolveResult { request, result },
        }
    }

    /// Create a new ResolveResult value
    pub(crate) fn build(self) -> ResolveResult {
        self.result
    }
}

/// The fundamental operation type that a caching resolver works with.
#[non_exhaustive]
#[derive(Debug)]
pub(crate) enum ResolverOperation {
    /// An operation that requests an IP address for a host name
    ResolveRequest(ResolveRequestInternal),

    /// An operation holding the result of looking up IP addresses for a host name
    ResolveResult(ResolveResult),

    /// An operation detailing an event that may cause the resolver to change how it
    /// distributes IP addresses to resolve requests
    HostEvent(HostEvent),
}

/// Type signature for the function that performs background task name lookup resolution
pub(crate) type ResolutionFunction = Box<dyn Fn(ResolveRequest) + Send + Sync>;

/// Configuration for the async recurrent task that handles all incoming ResolverOperation
/// instances.  This context is passed into the operation handler function a caching resolver
/// was created with, allowing it to do name lookups
pub(crate) struct OperationHandlerContext {
    pub(crate) resolution_function: ResolutionFunction,
}

impl Debug for OperationHandlerContext {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let mut formatter = f.debug_struct("OperationHandlerContext");
        formatter.finish()
    }
}

impl OperationHandlerContext {
    /// function object that will actually perform lookups.  Lookups are performed on the runtime
    /// associated with the caching resolver
    pub(crate) fn resolution_function(&self) -> &ResolutionFunction {
        &self.resolution_function
    }
}

pub(crate) trait CachingResolverState {
    fn handle_operation(
        &mut self,
        context: &OperationHandlerContext,
        operation: ResolverOperation,
    ) -> ();

    fn til_next_service_time(&self) -> Duration {
        Duration::MAX
    }

    fn handle_service(&mut self, _context: &OperationHandlerContext) {}
}

/// Represents the centralized, recurrent task that handles ResolverOperation instances
struct ResolverProcess<T>
where
    T: CachingResolverState,
{
    /// Operation handling context passed to the resolver's operation handler function on each
    /// incoming operation.
    context: OperationHandlerContext,

    /// input queue receiver, all communication from the outside world (including resolution task
    /// results) comes through here
    receiver: mpsc::UnboundedReceiver<ResolverOperation>,

    /// the (mutable) bookkeeping state (cache) the caching resolver uses to make resolution decisions
    state: T,
}

impl<T> ResolverProcess<T>
where
    T: CachingResolverState,
{
    fn new(
        state: T,
        internal_resolver: SharedDnsResolver,
        sender: Arc<mpsc::UnboundedSender<ResolverOperation>>,
        receiver: mpsc::UnboundedReceiver<ResolverOperation>,
        internal_resolution_timeout: Duration,
    ) -> Self {
        // build the resolver function that runs resolution as a background task on the tokio
        // runtime and then takes the result and sends it back to the resolver process via
        // the operation input channel
        let resolver = internal_resolver.clone();
        let operation_channel = sender.downgrade();
        let resolution_function: ResolutionFunction = Box::new(move |request| {
            let handle = tokio::runtime::Handle::current();
            let internal_name = request.name().to_string();
            let internal_resolver = resolver.clone();
            let internal_channel = operation_channel.clone();
            handle.spawn(async move {
                // internal_resolver is user_supplied and has unknown behavior.  By wrapping this
                // in a spawn API (rather than awaiting it directly), we can catch panics and keep them
                // from propagating
                let low_level_lookup =
                    tokio::spawn(
                        async move { internal_resolver.resolve_dns(&internal_name).await },
                    );

                let low_level_result=
                    // deref a doubly-nested result with mixed error types
                    tokio::time::timeout(internal_resolution_timeout, low_level_lookup)
                        .await
                        .map_err(ResolveDnsError::new) // Elapsed error type
                        .and_then(|res| res.map_err(ResolveDnsError::new)) // JoinError error type
                        .and_then(std::convert::identity);

                let caching_result = ResolverOperation::ResolveResult(
                    ResolveResultBuilder::new(request, low_level_result).build(),
                );

                // we only keep a weak reference to the channel sender so that it can clean up naturally
                let strong_channel_option = internal_channel.upgrade();
                if let Some(strong_channel) = strong_channel_option {
                    let _ = strong_channel.send(caching_result);
                }
            });
        });

        ResolverProcess {
            context: OperationHandlerContext {
                resolution_function,
            },
            receiver,
            state,
        }
    }

    /// Core recurrent loop that handles incoming operations
    async fn run(&mut self) {
        let receiver = &mut self.receiver;
        let context = &mut self.context;
        let state = &mut self.state;

        // runs until recv returns None implying all input queue Sender clones are gone
        loop {
            let service_timer = tokio::time::sleep(state.til_next_service_time());

            tokio::select! {
                recv_result = receiver.recv() => {
                    match recv_result {
                        Some(operation) => {
                            state.handle_operation(context, operation);
                        }
                        None => {
                            return;
                        }
                    }
                }
                _ = service_timer => {
                    state.handle_service(context);
                }
            }
        }
    }
}

/// Internal caching resolver implementation type that serves as the entry point for
/// resolution requests
#[derive(Debug)]
pub(crate) struct ResolverImpl {
    operation_channel: Arc<mpsc::UnboundedSender<ResolverOperation>>,
}

fn spawn_resolution_runtime<T>(mut resolver_process: ResolverProcess<T>)
where
    T: CachingResolverState + Send + 'static,
{
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_time()
            .worker_threads(1)
            .thread_name("caching-resolver-fallback-rt")
            .build()
            .unwrap();

        runtime.block_on(async move {
            resolver_process.run().await;
        });
    });
}

/// DNS resolver that uses `tokio::spawn_blocking` to resolve DNS using get_addrinfo (blocking)
/// Clone of the TokioDnsResolver found in aws-smithy-runtime
#[non_exhaustive]
#[derive(Debug, Default, Clone)]
struct DefaultDnsResolver;

impl DefaultDnsResolver {
    /// Creates a new get_addrinfo DNS resolver
    pub fn new() -> Self {
        Self
    }
}

impl ResolveDns for DefaultDnsResolver {
    fn resolve_dns<'a>(&'a self, name: &'a str) -> DnsFuture<'a> {
        let name = name.to_string();
        DnsFuture::new(async move {
            let result = tokio::task::spawn_blocking(move || (name, 0).to_socket_addrs()).await;
            match result {
                Err(join_failure) => Err(ResolveDnsError::new(std::io::Error::other(join_failure))),
                Ok(Ok(dns_result)) => Ok(dns_result.into_iter().map(|addr| addr.ip()).collect()),
                Ok(Err(dns_failure)) => Err(ResolveDnsError::new(dns_failure)),
            }
        })
    }
}

impl ResolverImpl {
    /// Creates a new resolver implementation
    fn new<T>(config: Arc<ResolverConfig>, state: T) -> Self
    where
        T: CachingResolverState + Send + 'static,
    {
        let (tx, rx): (
            mpsc::UnboundedSender<ResolverOperation>,
            mpsc::UnboundedReceiver<ResolverOperation>,
        ) = mpsc::unbounded_channel();

        let atx = Arc::new(tx);

        let caching_resolver = ResolverImpl {
            operation_channel: atx.clone(),
        };

        // Config resolver || basic getaddrinfo resolver
        let background_resolver = config
            .background_resolver()
            .unwrap_or(SharedDnsResolver::new(DefaultDnsResolver::new()));
        let mut resolver_process = ResolverProcess::<T>::new(
            state,
            background_resolver,
            atx,
            rx,
            config.background_resolution_timeout(),
        );

        // Config runtime || create a new runtime
        if let Some(config_runtime) = config.runtime() {
            config_runtime.spawn(async move {
                resolver_process.run().await;
            });
        } else {
            spawn_resolution_runtime(resolver_process);
        }

        caching_resolver
    }
}

impl ResolveDns for ResolverImpl {
    fn resolve_dns<'a>(&'a self, name: &'a str) -> DnsFuture<'a> {
        self.resolve(ResolveRequest::builder(name).build())
    }

    fn resolve<'a>(&'a self, request: ResolveRequest) -> DnsFuture<'a> {
        let (tx, rx) = oneshot::channel::<ResolveDnsResult>();
        let internal_request = ResolveRequestInternal {
            request,
            completion_callback: Box::new(move |result| {
                // if this fails, there's nothing we can do; it's likely the waiter is gone
                let _ = tx.send(result);
            }),
        };

        // kick off the resolve request
        let send_result = self
            .operation_channel
            .send(ResolverOperation::ResolveRequest(internal_request));

        DnsFuture::new(async move {
            if let Err(send_result_err) = send_result {
                return Err(ResolveDnsError::new(std::io::Error::other(send_result_err)));
            }

            let result = rx.await;

            result.unwrap_or_else(|err| Err(ResolveDnsError::new(std::io::Error::other(err))))
        })
    }

    fn notify(&self, event: HostEvent) -> ResolverResult {
        self.operation_channel
            .send(ResolverOperation::HostEvent(event))
            .map_err(|err| err.into())
    }
}

/// Creates a new caching DNS resolver.
///
/// This resolver uses a shared cache to distribute addresses to resolution requests via a round-robin IP
/// distribution scheme.  This resolver can be shared across a transfer manager's runtime
/// threads, multiple SDK clients, etc...  In general, the cache is used to complete resolution
/// requests quickly, while background resolves keep the cache fresh.
///
/// See [Cache module documentation](crate::cache) for behavioral details.
pub fn new_caching_resolver(config: ResolverConfig) -> SharedDnsResolver {
    let arc_config = Arc::new(config);

    let state = sra::SraCachingResolverState::new(arc_config.clone());
    SharedDnsResolver::new(ResolverImpl::new(arc_config, state))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::future::Future;
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    #[derive(Default, Debug)]
    struct ResolveSuccessState {}

    impl CachingResolverState for ResolveSuccessState {
        fn handle_operation(&mut self, _: &OperationHandlerContext, operation: ResolverOperation) {
            match operation {
                ResolverOperation::ResolveRequest(request) => {
                    let address: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
                    let addresses = vec![address];
                    let success_result: ResolveDnsResult = Ok(addresses);
                    (request.completion_callback)(success_result);
                }

                ResolverOperation::ResolveResult(_) => {}
                ResolverOperation::HostEvent(_) => {}
            }
        }
    }

    fn new_caching_resolver_mock_lookup_success(config: ResolverConfig) -> SharedDnsResolver {
        SharedDnsResolver::new(ResolverImpl::new(
            Arc::new(config),
            ResolveSuccessState::default(),
        ))
    }

    #[test]
    fn caching_resolver_lookup_success() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let handle = runtime.handle().clone();
        let resolver = new_caching_resolver_mock_lookup_success(
            ResolverConfig::builder()
                .with_runtime(handle.clone())
                .build(),
        );

        let lookup_future = resolver.resolve(ResolveRequest::builder("hello.world.com").build());
        let lookup_result = handle.block_on(lookup_future);

        assert!(lookup_result.is_ok());

        let addresses = lookup_result.unwrap();
        assert_eq!(1, addresses.len());

        let address = &addresses[0];
        assert_eq!("127.0.0.1", address.to_string());
    }

    #[derive(Default, Debug)]
    struct ResolveFailureState {}

    impl CachingResolverState for ResolveFailureState {
        fn handle_operation(&mut self, _: &OperationHandlerContext, operation: ResolverOperation) {
            match operation {
                ResolverOperation::ResolveRequest(request) => {
                    let failure_result: ResolveDnsResult =
                        Err(ResolveDnsError::new("Catastrophic Failure"));
                    (request.completion_callback)(failure_result);
                }

                ResolverOperation::ResolveResult(_) => {}
                ResolverOperation::HostEvent(_) => {}
            }
        }
    }

    fn new_caching_resolver_mock_lookup_failure(config: ResolverConfig) -> SharedDnsResolver {
        SharedDnsResolver::new(ResolverImpl::new(
            Arc::new(config),
            ResolveFailureState::default(),
        ))
    }

    #[test]
    fn caching_resolver_lookup_fail() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let handle = runtime.handle().clone();
        let resolver = new_caching_resolver_mock_lookup_failure(
            ResolverConfig::builder()
                .with_runtime(handle.clone())
                .build(),
        );

        let lookup_future = resolver.resolve(ResolveRequest::builder("hello.world.com").build());
        let lookup_result = handle.block_on(lookup_future);

        assert!(lookup_result.is_err());
    }

    #[derive(Default)]
    struct MockHostEventCachingResolverState {
        on_host_event_fn: Option<Box<dyn FnOnce(HostEvent) + Send + Sync>>,
    }

    impl CachingResolverState for MockHostEventCachingResolverState {
        fn handle_operation(&mut self, _: &OperationHandlerContext, operation: ResolverOperation) {
            match operation {
                ResolverOperation::ResolveRequest(_) => {}
                ResolverOperation::ResolveResult(_) => {}

                ResolverOperation::HostEvent(event) => {
                    let completion_callback = self.on_host_event_fn.take();
                    if let Some(callback) = completion_callback {
                        (callback)(event);
                    }
                }
            }
        }
    }

    fn new_caching_resolver_mock_host_event(
        config: ResolverConfig,
    ) -> (
        SharedDnsResolver,
        std::pin::Pin<Box<dyn Future<Output = HostEvent>>>,
    ) {
        let (tx, rx) = oneshot::channel::<HostEvent>();

        let resolver_state = MockHostEventCachingResolverState {
            on_host_event_fn: Some(Box::new(move |event: HostEvent| {
                let _ = tx.send(event);
            })),
        };

        let resolver = SharedDnsResolver::new(ResolverImpl::new(Arc::new(config), resolver_state));

        let event_future = async move || rx.await.unwrap();
        (resolver, Box::pin(event_future()))
    }

    #[test]
    fn caching_resolver_connection_error() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let handle = runtime.handle().clone();
        let (resolver, event_future) = new_caching_resolver_mock_host_event(
            ResolverConfig::builder()
                .with_runtime(handle.clone())
                .build(),
        );

        let address_penalty =
            HostEventAddressPenalty::builder(AddressPenaltyCategory::Fatal).build();
        let host_event = HostEvent::new(
            "localhost",
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            HostEventKind::AddressPenalty(address_penalty),
        );

        let notify_result = resolver.notify(host_event);
        assert!(notify_result.is_ok());

        let received_event = runtime.block_on(event_future);

        assert_eq!(IpAddr::V4(Ipv4Addr::LOCALHOST), received_event.address());
        assert_eq!("localhost", received_event.name());

        match received_event.kind() {
            HostEventKind::AddressPenalty(penalty_event) => {
                assert_eq!(AddressPenaltyCategory::Fatal, *penalty_event.category());
                assert!(penalty_event.source().is_none());
            }
            _ => {
                panic!("Unexpected event data");
            }
        }
    }

    use std::sync::Mutex;

    struct PassthroughResolverState {
        state: Arc<Mutex<sra::SraCachingResolverState>>,
    }

    impl PassthroughResolverState {
        fn new(config: Arc<ResolverConfig>) -> Self {
            Self {
                state: Arc::new(Mutex::new(sra::SraCachingResolverState::new(config))),
            }
        }
    }

    impl CachingResolverState for PassthroughResolverState {
        fn handle_operation(
            &mut self,
            context: &OperationHandlerContext,
            operation: ResolverOperation,
        ) {
            self.state
                .lock()
                .unwrap()
                .handle_operation(context, operation);
        }

        fn til_next_service_time(&self) -> Duration {
            self.state.lock().unwrap().til_next_service_time()
        }

        fn handle_service(&mut self, context: &crate::cache::OperationHandlerContext) {
            self.state.lock().unwrap().handle_service(context);
        }
    }

    #[test]
    fn caching_resolver_cleans_up_after_inactivity() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let handle = runtime.handle().clone();
        let config = ResolverConfig::builder()
            .with_runtime(handle.clone())
            .with_resolution_inactivity_period(Duration::from_secs(3))
            .build();
        let arc_config = Arc::new(config);
        let state = PassthroughResolverState::new(arc_config.clone());
        let arc_sra = state.state.clone();

        let resolver = SharedDnsResolver::new(ResolverImpl::new(arc_config.clone(), state));

        let host_name = "amazon.com";
        let lookup_future = resolver.resolve(ResolveRequest::builder(host_name).build());
        let _ = handle.block_on(lookup_future);

        assert!(arc_sra.lock().unwrap().has_host_entry(host_name));

        std::thread::sleep(Duration::from_secs(4));

        assert!(!arc_sra.lock().unwrap().has_host_entry(host_name));
    }
}
