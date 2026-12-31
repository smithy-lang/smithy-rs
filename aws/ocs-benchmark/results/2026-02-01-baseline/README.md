# Bare-metal results: baseline `3913f6112` (2026-02-01)

The current benchmark measured the AWS SDK for Rust at smithy-rs commit `3913f6112` on 2026-12-31.
`../2026-12-30-current` contains the results and comparison for `main` at commit `8dfa97996` from the same hosts.

| | |
|---|---|
| Serde | legacy `protocol_serde` for all five protocols |
| Endpoint resolver | rule tree |
| Region, OS | us-east-1, Amazon Linux 2023 |
| Toolchain | rustc 1.94.1 |
| Build | release profile with fat LTO and one codegen unit, jemalloc allocator |
| Samples | 3 for each host and mode. Each sample ran in a new process. The run schedule interleaved samples from the two sides. The tables use the median for each benchmark. |
| Metric | operations per CPU second, geometric mean |

## Results

### `m7i.metal-24xl`

Intel Xeon Platinum 8488C, governor `performance`, turbo off.

| Protocol | Benchmarks | stub | https |
|---|---:|---:|---:|
| AwsJson10 | 22 | 17,431 | 12,705 |
| RpcV2Cbor | 19 | 17,346 | 12,625 |
| AwsQuery | 10 | 10,876 | 8,521 |
| RestJson1 | 10 | 16,330 | 10,407 |
| RestXml | 10 | 16,573 | 10,389 |
| **Overall** | 71 | **16,026** | **11,332** |

### `m7g.metal`

Graviton3. The host has no governor or turbo controls.

| Protocol | Benchmarks | stub | https |
|---|---:|---:|---:|
| AwsJson10 | 22 | 16,566 | 9,077 |
| RpcV2Cbor | 19 | 16,485 | 8,884 |
| AwsQuery | 10 | 10,804 | 6,600 |
| RestJson1 | 10 | 14,265 | 7,144 |
| RestXml | 10 | 14,408 | 6,967 |
| **Overall** | 71 | **14,956** | **8,038** |

## Files

Each `<instance>/<mode>/sample*.json` file contains data from one harness run.

## Notes

- Do not compare stub results with https results. The modes measure different work.
- Each mode ran on its own host.
