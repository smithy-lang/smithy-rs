# Complete-client ops/CPU-sec benchmark

This benchmark measures complete AWS SDK for Rust client calls per CPU-second.
Each call starts with an input and ends with a typed output.
It includes serialization, endpoint resolution, SigV4 signing, retries, interceptors, timeouts, HTTP, and deserialization.
It uses the cross-SDK OCS model, 71 benchmarks, and canned responses.

| | |
|---|---|
| Metric | iterations / process CPU seconds (user + system, all threads) |
| Benchmarks | 71: AwsJson10 (22), RpcV2Cbor (19), AwsQuery (10), RestJson1 (10), RestXml (10) |
| Stop rule | 50,000 iterations or 5 s of CPU, whichever occurs first. Check every 100 iterations and measure at least 1 s of CPU. |
| Warmup | 1,000 calls per benchmark (the rule asks for at least 100) |
| Aggregation | geometric mean per protocol and overall |
| Modes | `stub`: in-process HTTP client. `https`: HTTP/1.1 over TLS 1.3 to a loopback server in another process. |

## Layout

| Path | What it is |
|---|---|
| `model/` | The shared benchmark model. Its `serde-benchmark` protocol tests define the benchmarks. Object payloads in this model use `@streaming`. |
| `model-extras/` | Endpoint rules for the five services. The build compiles these rules to `@endpointBdd`, which published SDK models use. |
| `codegen/` | Codegen decorator in Gradle project `:aws:ocs-benchmark-codegen`. It adds benchmark calls and canned responses to each generated client. |
| `build.gradle.kts` | Generates the five clients with the settings a published AWS SDK crate gets. |
| `harness/` | Cargo workspace for `ocs-benchmark` and the https fixture server, `ocs-fixture-server`. |
| `scripts/` | Tools for source bundles, bare-metal runs, and baseline/current comparison. |

All benchmark files are in this directory, except three lines in `settings.gradle.kts` and one line in `SchemaSerdeAllowlist` (`SchemaDecorator.kt`).
This layout lets the current benchmark replace the same directory in an older commit.
The allowlist line is outside this directory. A baseline commit selects serde from its own allowlist.

## Run it locally

```bash
./gradlew :aws:ocs-benchmark:assemble          # generate the five clients
cd aws/ocs-benchmark/harness
cargo build --release                          # binary: <repo>/target/release/ocs-benchmark
../../../target/release/ocs-benchmark          # all 71, stub mode, about six minutes
```

Use `--help` to see all options. Common options are:

```bash
ocs-benchmark --list                               # the benchmark ids
ocs-benchmark --protocol rpcv2Cbor                 # one protocol
ocs-benchmark --filter PutItem                     # ids containing a substring
ocs-benchmark --output run.json                    # where the run file goes
ocs-benchmark --runtime current-thread             # default is tokio's multi-thread runtime
ocs-benchmark --min-cpu-seconds 0.5 --min-measure-cpu-seconds 0.2 --min-iterations 5000   # a quick look, not a result
```

The process exits with a nonzero status if any benchmark fails.
The harness does not drop failed benchmarks from a run.

### https mode

```bash
ocs-benchmark --mode https
```

The https server is `ocs-fixture-server` in `harness/src/bin/ocs-fixture-server.rs`.
The harness builds it with the benchmark.
Its HTTPS port uses HTTP/1.1, TLS 1.3, and a self-signed certificate that it creates at startup.
The plain HTTP control port accepts a response through `POST /fixture`.
The HTTPS port returns the most recent response.
The server uses no HTTP library and starts one thread per connection.

By default, the harness starts the server next to its own binary and stops it after the run.
An unexpected harness exit also makes the server exit.
Use `--fixture-server-bin` to select a different binary.
Use `--fixture-server HOST:PORT --fixture-control HOST:PORT` to select a running server.
The run file records server CPU time in `environment.fixture_server_cpu_seconds`.
The metric excludes this CPU time.

## Measurement boundaries

* The measured window starts at `send()` on a fluent builder and ends after the output checks.
  The harness waits for each call before it starts the next call.
* Input construction is outside the measured window.
  The harness builds inputs for the next 100 calls between CPU clock readings.
  The rule measures the client call, not application builder code.
  The harness builds response bytes one time for each benchmark.
* Every call must succeed.
  For response benchmarks, each call checks the output members that contain benchmark data.
  An object payload must match the served length.
  A failed call or skipped body fails the run.
  Request benchmarks have no output checks.
  Response benchmarks with empty `_Baseline` or `_Example` responses also have no output checks.
* Before measurement, each benchmark makes one checked call.
  In stub mode, the harness also checks the request.
  The request must use the resolved regional endpoint and contain a SigV4 `Authorization` header.
  A declared `Content-Length` must match the body.
* The harness checks an object payload by length.
  The measured call reads the complete `ByteStream`.
  The client checks the response checksum during this read.
* The clients use static credentials, Region `us-east-1`, default retries and timeouts, and `BehaviorVersion::latest()`.
  Each comparison side uses its own `latest()`.
  A newer behavior version can enable different defaults.
  The run file records the version in `metadata.behavior_version`.

The following choices affect comparisons:

* **Build.** The release profile uses fat LTO, which optimizes the clients, the runtime crates, and the harness as one unit.
  It also uses one codegen unit, so that the compiler optimizes each crate as a whole.
  The harness and the fixture server use jemalloc (`tikv-jemallocator`) as their global allocator.
  The run file records these settings in `metadata.environment.allocator`, `metadata.environment.build.lto`, and
  `metadata.environment.build.codegen_units`.
  An application that uses the Cargo release defaults and the system allocator gets lower numbers.
* **CPU clock.** `clock_gettime(CLOCK_PROCESS_CPUTIME_ID)` measures user and system CPU time across all process threads.
  It measures the same quantity as `getrusage(RUSAGE_SELF)` and has nanosecond resolution.
* **Runtime.** The harness uses Tokio's multi-thread runtime with its default worker count.
  This is the runtime that `#[tokio::main]` creates.
  The benchmark future runs as a spawned task, not on the `block_on` thread.
  Idle workers park. In stub mode, CPU/wall stays near 1.0.
* **Endpoint.** Stub mode does not configure an endpoint.
  Each call resolves the service's regional endpoint from the endpoint rules and Region.
  The harness checks the first request for each benchmark.
  In https mode, the server address is the endpoint.
  Resolution uses the custom-endpoint branch of the rule set.
* **Endpoint resolver.** Published SDK models have `@endpointBdd`, and their clients use the BDD resolver.
  The build applies the Smithy `compileBdd` transform to the rule sets in `model-extras/`.
  The clients then use the same resolver.
  A baseline commit without a BDD generator retains the rule-tree resolver that its SDK used.
  The endpoint step then differs between the two sides. This difference is part of the comparison.
  The BDD resolver caches its last result. After the first call, each benchmark call is a cache hit.
  The rule-tree resolver evaluates the rules on each call.
* **Serde.** All five clients use schema serde.
  `SchemaSerdeAllowlist` in `SchemaDecorator.kt` lists the benchmark namespace `com.amazonaws.sdk.benchmark`.
  Without this entry, the rpcv2Cbor, awsQuery, and restXml clients use the legacy `protocol_serde` code.
  A baseline commit that has no schema serde uses the legacy code for all protocols.
  A baseline commit that has schema serde but not the allowlist entry uses it only for the two JSON protocols.
  Most published rpcv2Cbor, awsQuery, and restXml clients, which include `aws-sdk-s3`, still use the legacy code.
  For these protocols, the benchmark measures the SDK's target serde path.
  The run file records `serde` and `endpoint_resolver` in `metadata.environment.build`.
  `compare-ocs.py` prints both values.
* **`PutObject` signing.** The benchmark services are not Amazon S3 and do not get the S3 customizations.
  SigV4 calculates SHA-256 of the complete request body for `PutObject`.
  The benchmark body is a `ByteStream` that contains in-memory bytes.
  `aws-sdk-s3` signs such a body in the same way.
  `aws-sdk-s3` does not calculate the payload SHA-256 for a body that is not in memory, such as a file.
  It also skips this calculation when the application sets `disable_payload_signing()`.
  It sends `STREAMING-UNSIGNED-PAYLOAD-TRAILER` or `UNSIGNED-PAYLOAD`.
  The `PutObject` benchmarks also supply `ChecksumCRC64NVME`.
  Therefore, the SDK does not calculate a request checksum.
  An application that supplies no checksum gets CRC32 by default. The benchmarks do not measure this calculation.
  The restXml and restJson1 `PutObject` benchmarks measure a signed upload from memory with a supplied checksum.
  They do not measure an upload from a file or the default request checksum.
* **Streaming payloads.** `GetObjectOutput.Body` and `PutObjectInput.Body` target a `@streaming` blob, as they do in the Amazon S3 model.
  The clients use `ByteStream` for these members, as S3 clients do.
  A `PutObject` benchmark sends a `ByteStream` that contains in-memory bytes.
  A `GetObject` benchmark reads the complete `ByteStream` during the measured call.
  The client checks the CRC64NVME response checksum during this read.
  The request and response bytes are the same as those for a blob that is not streaming.
* **Stub transport.** The `HttpClient` reads the complete request body and returns a new view of the same response bytes.
  This mode uses no sockets.
* **https transport.** The SDK's default client (`aws-smithy-http-client`: hyper 1.x, rustls, aws-lc-rs).
  It uses the server address as its endpoint.
  The client cannot disable certificate verification.
  The harness reads the self-signed certificate one time and installs it as the only trust anchor.
  Certificate verification stays enabled.
* **Minimal responses.** A request benchmark receives the smallest response that the operation accepts.
  The restXml client always parses the `CopyObject` body and rejects an empty body.
  Therefore,
  `restXml_CopyObjectRequest_Baseline`, `restXml_CopyObjectRequest_M` and `restXml_CopyObjectOutput_Baseline`
  receive `<CopyObjectResult/>`.
  A client that accepts an empty body can receive no body for these cases.
* **Workload fingerprints.** Each benchmark records SHA-256 over the operation, input parameters, status, and response body.
  The fingerprints show whether different runs measured the same workload.
  The three benchmarks above differ from an SDK that serves an empty body, by those 19 response bytes.
* **`WideTypes`.** Codegen excludes the model's `WideTypes` operation.
  None of the 71 benchmarks use it.
  The February 2026 baseline cannot generate its BigInteger members for rpcv2Cbor.

## Results on bare metal

Comparable results require a quiet bare-metal host.
Use `m7i.metal-24xl` (x86-64) or `m7g.metal` (Graviton) in us-east-1.
Use Amazon Linux 2023, governor `performance`, and turbo off.
The runner configures these settings:

```bash
pip install boto3

# once per account: the S3 bucket, and an IAM role and instance profile limited to the benchmark's prefix in it
python3 aws/ocs-benchmark/scripts/run-metal-benchmarks.py setup-infra

# print the plan and the script the host would run; launches nothing
python3 aws/ocs-benchmark/scripts/run-metal-benchmarks.py --dry-run \
    --baseline-ref 3913f6112

# the real thing: baseline and current, stub and https, three interleaved samples each
python3 aws/ocs-benchmark/scripts/run-metal-benchmarks.py \
    --baseline-ref 3913f6112

# Graviton
python3 aws/ocs-benchmark/scripts/run-metal-benchmarks.py --instance-type m7g.metal \
    --baseline-ref 3913f6112
```

The runner does these steps:

1. `make-bundle.py` packages each side as a source bundle.
   Each bundle contains generated clients, their runtime crates, and the harness.
   For the baseline, the script creates a Git worktree for the commit.
   It copies this directory over the worktree and generates clients there.
   The baseline commit supplies the SDK code, and both sides use the current benchmark.
   Each bundle contains its resolved `Cargo.lock`.
   It also records a source digest and the presence of uncommitted benchmark changes.
   Before upload, the runner builds each bundle outside the repository and runs every benchmark briefly.
   Use `--skip-verify` to omit this verification.
2. The runner uploads the bundles to S3.
   It creates an instance without a key pair in the VPC's default security group.
   It controls the instance through SSM.
3. The host installs the pinned Rust toolchain.
   It sets the governor and disables turbo.
   It stops if either setting fails.
   It builds both bundles with the same toolchain and `--locked`.
   It runs `stub baseline, stub current, https baseline, https current` three times.
   Each sample uses a new process.
   The two sides exchange order on every other sample.
   Both sides use the current side's fixture server binary.
   The comparison excludes the server.
4. The runner downloads run files to `aws/ocs-benchmark/build/metal-runs/<run-id>/results/<mode>/<side>/`.
   It then calls the EC2 termination API for the instance.

If a host sample fails, the run exits with a nonzero status and prints no comparison command.
The runner still calls the EC2 termination API.
It keeps the instance only when it cannot download result files that exist on the host.

A run ID identifies one run.
The runner rejects an ID when its S3 prefix or local directory already contains results.
`--bench-args` accepts only `--protocol`, `--filter`, and `--all-model-cases`.
Options that change measurement require `--allow-nonconforming-host`.
This option also permits an instance type that is not bare metal.
These runs are not results, and `compare-ocs.py` reports this condition.

The instance costs about $5 an hour.
A full run takes about an hour and a half.
The instance uses its termination behavior after `--max-hours`, which defaults to 6.
This termination does not depend on the runner process.
The `cleanup` command calls the EC2 termination API for the instance in the state file.
The host needs internet egress for rustup and crates.io.

Compare one mode at a time:

```bash
R=aws/ocs-benchmark/build/metal-runs/<run-id>/results
python3 aws/ocs-benchmark/scripts/compare-ocs.py \
    --baseline $R/stub/baseline/*.json --current $R/stub/current/*.json \
    --out results/smithy-rs/stub_m7imetal24xl_ocs_results
python3 aws/ocs-benchmark/scripts/compare-ocs.py \
    --baseline $R/https/baseline/*.json --current $R/https/current/*.json \
    --out results/smithy-rs/https_m7imetal24xl_ocs_results
```

`compare-ocs.py` calculates the median of each benchmark's samples and then calculates geometric means.
A geometric mean can hide a large change in one benchmark.
The report also lists the benchmarks with the largest losses and gains.
`<out>.json` contains each benchmark.
It writes a cross-SDK file with `metadata`, `benchmarks`, and `summary`.
It sets `metadata.lang` to `Rust (stub)` or `Rust (real https)`.

The script records comparability problems in `metadata.comparability_warnings`.
These problems include different instance types, compilers, stop rules, compiler flags, LTO settings, codegen-units settings, allocators, or third-party crate versions.
They also include different benchmark sources, nonstandard settings, inconsistent samples, fingerprints, or a dirty tree.
The script warns about fewer than three samples.
It also warns about unsupported hosts, unpinned governors, and enabled turbo.
It rejects mixed modes, traced runs, and runs that do not contain exactly the 71 benchmarks.
Use `--allow-partial` to compare a subset and mark the output as `partial`.

The baseline is the SDK from 1 February 2026 at commit `3913f6112`.
Both sides use the toolchain in `rust-toolchain.toml`.
Each side starts with the checked-in harness `Cargo.lock`.
Bundle creation resolves that lockfile against the side's runtime crates.
Therefore, both sides use the same tokio, hyper, and rustls versions when baseline requirements permit.
Each host builds the exact versions in the bundle lockfile.
An older baseline dependency, such as `sha2`, remains part of the baseline.
`compare-ocs.py` warns when tokio, hyper, rustls, or aws-lc-rs differ between the sides.

## dial9

[dial9](https://crates.io/crates/dial9) records Tokio task polls, worker parks and wakes, scheduling delays, and CPU profile samples.
It attributes stack samples to the active task.
The harness adds three marker events for each benchmark.
`CaseStarted` marks the start of warmup.
`MeasurementStarted` marks the end of warmup.
`CaseFinished` marks the end of the case.
These markers let you select one benchmark or its measured phase.

Trace recording uses CPU, so tracing uses a separate build.
A traced run is never a result.
Its summary states this condition, and its run file contains `metadata.telemetry`.
`compare-ocs.py` rejects traced runs.

```bash
cd aws/ocs-benchmark/harness
RUSTFLAGS="--cfg tokio_unstable -C force-frame-pointers=yes" \
    cargo build --release --features dial9 --target-dir ../../../target/ocs-dial9

../../../target/ocs-dial9/release/ocs-benchmark --filter PutItemRequest_BinaryData_L \
    --dial9-trace-dir /var/tmp/ocs-dial9 --output /var/tmp/ocs-dial9/traced-run.json
```

* `--cfg tokio_unstable` lets dial9 follow task IDs, spawn locations, and wakes.
  Without it, the trace has less task attribution.
  `-C force-frame-pointers=yes` completes stacks on x86-64.
* Scheduler events and kernel stacks require `kernel.perf_event_paranoid` at 1 or lower.
  Use `sudo sysctl -w kernel.perf_event_paranoid=1`.
* Store traces on a real disk.
  `/tmp` is a tmpfs on Amazon Linux 2023.
  `--dial9-max-disk-mb` limits the directory to 4096 MiB by default.
  Dial9 drops the oldest segments above this limit.

View a trace:

```bash
cargo install --locked dial9 --features cli
dial9 serve --local-dir /var/tmp/ocs-dial9
```

On metal, add `--dial9` to `run-metal-benchmarks.py`.
After measurement, the host builds the traced binary.
It records one traced pass of the current side for each mode.
It uploads traces to `s3://<bucket>/<prefix>/<arch>/<run-id>/traces/<mode>/`.
The runner also downloads them next to the results.
`--dial9-args "--filter PutItem"` narrows the traced pass.

## Tests

```bash
cd aws/ocs-benchmark/harness && cargo test --release
python3 -m unittest discover -s aws/ocs-benchmark/scripts/tests
```
