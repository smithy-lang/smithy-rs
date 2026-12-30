# Bare-metal results: baseline `3913f6112` (2026-02-01)

The current benchmark measured the AWS SDK for Rust at smithy-rs commit `3913f6112` on 2026-12-28.
`../2026-12-28-current` contains the results and comparison for `main` at commit `0dd9c4a13` from the same hosts.

| | |
|---|---|
| Serde | legacy `protocol_serde` for all five protocols |
| Endpoint resolver | rule tree |
| Region, OS | us-east-1, Amazon Linux 2023 |
| Toolchain | rustc 1.94.1 |
| Samples | 3 for each host and mode. Each sample ran in a new process. The run schedule interleaved samples from the two sides. The tables use the median for each benchmark. |
| Metric | operations per CPU second, geometric mean |

## Results

### `m7i.metal-24xl`

Intel Xeon Platinum 8488C, governor `performance`, turbo off.

| Protocol | Benchmarks | stub | https |
|---|---:|---:|---:|
| AwsJson10 | 22 | 12,978 | 8,958 |
| RpcV2Cbor | 19 | 12,313 | 8,645 |
| AwsQuery | 10 | 8,427 | 6,316 |
| RestJson1 | 10 | 12,356 | 7,658 |
| RestXml | 10 | 12,466 | 7,633 |
| **Overall** | 71 | **11,891** | **8,078** |

### `m7g.metal`

Graviton3. The host has no governor or turbo controls.

| Protocol | Benchmarks | stub | https |
|---|---:|---:|---:|
| AwsJson10 | 22 | 12,468 | 6,534 |
| RpcV2Cbor | 19 | 12,033 | 6,239 |
| AwsQuery | 10 | 8,255 | 4,858 |
| RestJson1 | 10 | 10,982 | 5,229 |
| RestXml | 10 | 10,817 | 5,229 |
| **Overall** | 71 | **11,220** | **5,813** |

## Files

Each `<instance>/<mode>/sample*.json` file contains data from one harness run.

## Notes

- Do not compare stub results with https results. The modes measure different work.
- Each mode ran on its own host.
