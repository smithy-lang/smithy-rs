# Bare-metal results: `main` at `8dfa97996` (2026-12-30)

The benchmark measured the AWS SDK for Rust at smithy-rs `main` commit `8dfa97996` on 2026-12-31.
The run files record commit `3195b8376`. This commit added `codegen-units = 1` to the benchmark on `8dfa97996`.
`../2026-02-01-baseline` contains the results for commit `3913f6112` (2026-02-01).
The benchmark measured this baseline on the same hosts in the same runs.

| | |
|---|---|
| Serde | schema serde for all five protocols (baseline: legacy) |
| Endpoint resolver | BDD (baseline: rule tree) |
| Region, OS | us-east-1, Amazon Linux 2023 |
| Toolchain | rustc 1.94.1 |
| Build | release profile with fat LTO and one codegen unit, jemalloc allocator |
| Samples | 3 for each host and mode. Each sample ran in a new process. The run schedule interleaved samples from the two sides. The tables use the median for each benchmark. |
| Metric | operations per CPU second, geometric mean |

## Overall

| Instance | Mode | Baseline | Current | Change | CPU time per operation |
|---|---|---:|---:|---:|---:|
| `m7i.metal-24xl` | stub | 16,026 | 25,874 | +61.46% | 38.1% less |
| `m7i.metal-24xl` | https | 11,332 | 15,899 | +40.30% | 28.7% less |
| `m7g.metal` | stub | 14,956 | 27,516 | +83.98% | 45.6% less |
| `m7g.metal` | https | 8,038 | 11,325 | +40.90% | 29.0% less |

## `m7i.metal-24xl`

Intel Xeon Platinum 8488C, governor `performance`, turbo off.

| Protocol | Benchmarks | stub baseline | stub current | Change | https baseline | https current | Change |
|---|---:|---:|---:|---:|---:|---:|---:|
| AwsJson10 | 22 | 17,431 | 28,916 | +65.89% | 12,705 | 18,296 | +44.00% |
| RpcV2Cbor | 19 | 17,346 | 28,036 | +61.63% | 12,625 | 17,896 | +41.75% |
| AwsQuery | 10 | 10,876 | 14,939 | +37.36% | 8,521 | 10,651 | +25.01% |
| RestJson1 | 10 | 16,330 | 27,580 | +68.89% | 10,407 | 14,970 | +43.84% |
| RestXml | 10 | 16,573 | 28,265 | +70.55% | 10,389 | 14,781 | +42.27% |

## `m7g.metal`

Graviton3. The host has no governor or turbo controls.

| Protocol | Benchmarks | stub baseline | stub current | Change | https baseline | https current | Change |
|---|---:|---:|---:|---:|---:|---:|---:|
| AwsJson10 | 22 | 16,566 | 30,735 | +85.53% | 9,077 | 12,898 | +42.10% |
| RpcV2Cbor | 19 | 16,485 | 30,006 | +82.02% | 8,884 | 12,561 | +41.39% |
| AwsQuery | 10 | 10,804 | 17,356 | +60.65% | 6,600 | 8,517 | +29.05% |
| RestJson1 | 10 | 14,265 | 27,950 | +95.94% | 7,144 | 10,284 | +43.96% |
| RestXml | 10 | 14,408 | 28,556 | +98.19% | 6,967 | 10,232 | +46.85% |

## Benchmarks that became slower

A geometric mean can hide a large change in one benchmark.
The following benchmarks are at least 5% slower than the baseline.

| Instance | Mode | Benchmark | Baseline | Current | Change |
|---|---|---|---:|---:|---:|
| `m7i.metal-24xl` | stub | `awsQuery_GetMetricDataResponse_M` | 10,517 | 7,914 | -24.75% |
| `m7i.metal-24xl` | stub | `awsQuery_GetMetricDataResponse_L` | 1,602 | 809 | -49.48% |
| `m7i.metal-24xl` | https | `awsQuery_GetMetricDataResponse_M` | 8,506 | 6,787 | -20.22% |
| `m7i.metal-24xl` | https | `awsQuery_GetMetricDataResponse_L` | 1,472 | 778 | -47.16% |
| `m7g.metal` | stub | `awsQuery_GetMetricDataResponse_M` | 12,327 | 10,978 | -10.94% |
| `m7g.metal` | stub | `awsQuery_GetMetricDataResponse_L` | 2,212 | 1,232 | -44.29% |
| `m7g.metal` | https | `awsQuery_GetMetricDataResponse_L` | 1,860 | 1,116 | -40.01% |

The two awsQuery response benchmarks use schema serde on the current side.
All results not listed in the table are at least 5% faster, with one exception.
`awsQuery_GetMetricDataResponse_M` is 4.93% slower on `m7g.metal` in https mode.

## Files

Each `<instance>/<mode>/` directory contains:

- `sample*.json`: the run files from the harness for this commit.
- `comparison.json`: the output of `scripts/compare-ocs.py` for the baseline run files and these run files. It contains each benchmark.

## Notes

- Do not compare stub results with https results. The modes measure different work.
- Each mode ran on its own host.
- These results replace the earlier results for 2026-12-30, which used fat LTO and jemalloc with the default number of codegen units.
