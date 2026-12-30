# Bare-metal results: `main` at `0dd9c4a13` (2026-12-28)

The benchmark measured the AWS SDK for Rust at smithy-rs `main` commit `0dd9c4a13` on 2026-12-28.
The local checkout added this benchmark to that commit.
The run files record commit `88875d670`. This is the local commit that added the benchmark to `0dd9c4a13`.
The baseline is commit `3913f6112` (2026-02-01) in `../2026-02-01-baseline`, measured on the same hosts in the same runs.

| | |
|---|---|
| Serde | schema serde for all five protocols (baseline: legacy) |
| Endpoint resolver | BDD (baseline: rule tree) |
| Region, OS | us-east-1, Amazon Linux 2023 |
| Toolchain | rustc 1.94.1 |
| Samples | 3 for each host and mode. Each sample ran in a new process. The run schedule interleaved samples from the two sides. The tables use the median for each benchmark. |
| Metric | operations per CPU second, geometric mean |

## Overall

| Instance | Mode | Baseline | Current | Change | CPU time per operation |
|---|---|---:|---:|---:|---:|
| `m7i.metal-24xl` | stub | 11,891 | 17,071 | +43.56% | 30.3% less |
| `m7i.metal-24xl` | https | 8,078 | 10,713 | +32.61% | 24.6% less |
| `m7g.metal` | stub | 11,220 | 17,458 | +55.6% | 35.7% less |
| `m7g.metal` | https | 5,813 | 7,457 | +28.28% | 22.0% less |

## `m7i.metal-24xl`

Intel Xeon Platinum 8488C, governor `performance`, turbo off.

| Protocol | Benchmarks | stub baseline | stub current | Change | https baseline | https current | Change |
|---|---:|---:|---:|---:|---:|---:|---:|
| AwsJson10 | 22 | 12,978 | 18,593 | +43.27% | 8,958 | 12,061 | +34.63% |
| RpcV2Cbor | 19 | 12,313 | 17,932 | +45.64% | 8,645 | 11,620 | +34.41% |
| AwsQuery | 10 | 8,427 | 10,928 | +29.68% | 6,316 | 7,616 | +20.59% |
| RestJson1 | 10 | 12,356 | 18,417 | +49.04% | 7,658 | 10,381 | +35.55% |
| RestXml | 10 | 12,466 | 18,656 | +49.66% | 7,633 | 10,267 | +34.52% |

## `m7g.metal`

Graviton3. The host has no governor or turbo controls.

| Protocol | Benchmarks | stub baseline | stub current | Change | https baseline | https current | Change |
|---|---:|---:|---:|---:|---:|---:|---:|
| AwsJson10 | 22 | 12,468 | 19,015 | +52.52% | 6,534 | 8,140 | +24.57% |
| RpcV2Cbor | 19 | 12,033 | 18,503 | +53.77% | 6,239 | 8,076 | +29.44% |
| AwsQuery | 10 | 8,255 | 12,007 | +45.45% | 4,858 | 5,911 | +21.68% |
| RestJson1 | 10 | 10,982 | 18,030 | +64.18% | 5,229 | 7,109 | +35.94% |
| RestXml | 10 | 10,817 | 18,241 | +68.63% | 5,229 | 6,998 | +33.83% |

## Benchmarks that became slower

A geometric mean can hide a large change in one benchmark.
The following benchmarks are at least 5% slower than the baseline.

| Instance | Mode | Benchmark | Baseline | Current | Change |
|---|---|---|---:|---:|---:|
| `m7i.metal-24xl` | stub | `awsQuery_GetMetricDataResponse_L` | 1,354 | 744 | -45.07% |
| `m7i.metal-24xl` | stub | `awsQuery_GetMetricDataResponse_M` | 8,356 | 6,749 | -19.23% |
| `m7i.metal-24xl` | https | `awsQuery_GetMetricDataResponse_L` | 1,244 | 712 | -42.77% |
| `m7i.metal-24xl` | https | `awsQuery_GetMetricDataResponse_M` | 6,464 | 5,500 | -14.92% |
| `m7g.metal` | stub | `awsQuery_GetMetricDataResponse_L` | 1,839 | 1,150 | -37.47% |
| `m7g.metal` | stub | `awsQuery_GetMetricDataResponse_M` | 9,532 | 8,929 | -6.33% |
| `m7g.metal` | https | `awsQuery_GetMetricDataResponse_L` | 1,539 | 1,019 | -33.83% |

The two awsQuery response benchmarks use schema serde on the current side.
All results not listed in the table are at least 5% faster, with one exception.
`awsQuery_GetMetricDataResponse_M` is 3.82% slower on `m7g.metal` in https mode.

## Files

Each `<instance>/<mode>/` directory contains:

- `sample*.json`: the run files from the harness for this commit.
- `comparison.json`: the output of `scripts/compare-ocs.py` for the baseline run files and these run files. It contains each benchmark.

## Notes

- Do not compare stub results with https results. The modes measure different work.
- Each mode ran on its own host.
- The dial9 traces from these runs are not in the repository.
