# Bare-metal results: baseline `3913f6112` (2026-02-01)

The current benchmark measured the AWS SDK for Rust at smithy-rs commit `3913f6112` on 2026-12-30.
`../2026-12-30-current` contains the results and comparison for `main` at commit `91d564c07` from the same hosts.

| | |
|---|---|
| Serde | legacy `protocol_serde` for all five protocols |
| Endpoint resolver | rule tree |
| Region, OS | us-east-1, Amazon Linux 2023 |
| Toolchain | rustc 1.94.1 |
| Build | release profile with fat LTO, jemalloc allocator |
| Samples | 3 for each host and mode. Each sample ran in a new process. The run schedule interleaved samples from the two sides. The tables use the median for each benchmark. |
| Metric | operations per CPU second, geometric mean |

## Results

### `m7i.metal-24xl`

Intel Xeon Platinum 8488C, governor `performance`, turbo off.

| Protocol | Benchmarks | stub | https |
|---|---:|---:|---:|
| AwsJson10 | 22 | 17,008 | 12,165 |
| RpcV2Cbor | 19 | 16,739 | 11,995 |
| AwsQuery | 10 | 10,619 | 8,244 |
| RestJson1 | 10 | 15,786 | 9,965 |
| RestXml | 10 | 16,017 | 9,930 |
| **Overall** | 71 | **15,551** | **10,841** |

### `m7g.metal`

Graviton3. The host has no governor or turbo controls.

| Protocol | Benchmarks | stub | https |
|---|---:|---:|---:|
| AwsJson10 | 22 | 15,998 | 8,656 |
| RpcV2Cbor | 19 | 15,836 | 8,486 |
| AwsQuery | 10 | 10,617 | 6,343 |
| RestJson1 | 10 | 13,802 | 6,685 |
| RestXml | 10 | 13,914 | 6,771 |
| **Overall** | 71 | **14,462** | **7,677** |

## Files

Each `<instance>/<mode>/sample*.json` file contains data from one harness run.

## Notes

- Do not compare stub results with https results. The modes measure different work.
- Each mode ran on its own host.
