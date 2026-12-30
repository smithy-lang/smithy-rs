# Bare-metal results: `main` at `91d564c07` (2026-12-30)

The benchmark measured the AWS SDK for Rust at smithy-rs `main` commit `91d564c07` on 2026-12-30.
The run files record commit `f9a3e2161`. This local commit added fat LTO and jemalloc to the benchmark on `91d564c07`.
`../2026-02-01-baseline` contains the results for commit `3913f6112` (2026-02-01).
The benchmark measured this baseline on the same hosts in the same runs.

| | |
|---|---|
| Serde | schema serde for all five protocols (baseline: legacy) |
| Endpoint resolver | BDD (baseline: rule tree) |
| Region, OS | us-east-1, Amazon Linux 2023 |
| Toolchain | rustc 1.94.1 |
| Build | release profile with fat LTO, jemalloc allocator |
| Samples | 3 for each host and mode. Each sample ran in a new process. The run schedule interleaved samples from the two sides. The tables use the median for each benchmark. |
| Metric | operations per CPU second, geometric mean |

## Overall

| Instance | Mode | Baseline | Current | Change | CPU time per operation |
|---|---|---:|---:|---:|---:|
| `m7i.metal-24xl` | stub | 15,551 | 25,157 | +61.77% | 38.2% less |
| `m7i.metal-24xl` | https | 10,841 | 15,685 | +44.69% | 30.9% less |
| `m7g.metal` | stub | 14,462 | 26,393 | +82.50% | 45.2% less |
| `m7g.metal` | https | 7,677 | 11,121 | +44.86% | 31.0% less |

## `m7i.metal-24xl`

Intel Xeon Platinum 8488C, governor `performance`, turbo off.

| Protocol | Benchmarks | stub baseline | stub current | Change | https baseline | https current | Change |
|---|---:|---:|---:|---:|---:|---:|---:|
| AwsJson10 | 22 | 17,008 | 28,080 | +65.09% | 12,165 | 18,129 | +49.02% |
| RpcV2Cbor | 19 | 16,739 | 27,101 | +61.91% | 11,995 | 17,631 | +46.99% |
| AwsQuery | 10 | 10,619 | 14,543 | +36.96% | 8,244 | 10,445 | +26.71% |
| RestJson1 | 10 | 15,786 | 27,058 | +71.41% | 9,965 | 14,754 | +48.06% |
| RestXml | 10 | 16,017 | 27,579 | +72.19% | 9,930 | 14,581 | +46.83% |

## `m7g.metal`

Graviton3. The host has no governor or turbo controls.

| Protocol | Benchmarks | stub baseline | stub current | Change | https baseline | https current | Change |
|---|---:|---:|---:|---:|---:|---:|---:|
| AwsJson10 | 22 | 15,998 | 29,087 | +81.82% | 8,656 | 12,539 | +44.86% |
| RpcV2Cbor | 19 | 15,836 | 28,995 | +83.09% | 8,486 | 12,418 | +46.34% |
| AwsQuery | 10 | 10,617 | 16,600 | +56.36% | 6,343 | 8,372 | +32.00% |
| RestJson1 | 10 | 13,802 | 27,283 | +97.67% | 6,685 | 10,226 | +52.96% |
| RestXml | 10 | 13,914 | 27,418 | +97.06% | 6,771 | 10,001 | +47.71% |

## Benchmarks that became slower

A geometric mean can hide a large change in one benchmark.
The following benchmarks are at least 5% slower than the baseline.

| Instance | Mode | Benchmark | Baseline | Current | Change |
|---|---|---|---:|---:|---:|
| `m7i.metal-24xl` | stub | `awsQuery_GetMetricDataResponse_L` | 1,655 | 801 | -51.62% |
| `m7i.metal-24xl` | stub | `awsQuery_GetMetricDataResponse_M` | 10,462 | 7,775 | -25.68% |
| `m7i.metal-24xl` | https | `awsQuery_GetMetricDataResponse_L` | 1,506 | 768 | -49.00% |
| `m7i.metal-24xl` | https | `awsQuery_GetMetricDataResponse_M` | 8,335 | 6,661 | -20.09% |
| `m7g.metal` | stub | `awsQuery_GetMetricDataResponse_L` | 2,270 | 1,197 | -47.28% |
| `m7g.metal` | stub | `awsQuery_GetMetricDataResponse_M` | 12,180 | 10,538 | -13.48% |
| `m7g.metal` | https | `awsQuery_GetMetricDataResponse_L` | 1,882 | 1,086 | -42.27% |

The two awsQuery response benchmarks use schema serde on the current side.
All results not listed in the table are at least 5% faster, with one exception.
`awsQuery_GetMetricDataResponse_M` is 1.72% slower on `m7g.metal` in https mode.

## Files

Each `<instance>/<mode>/` directory contains:

- `sample*.json`: the run files from the harness for this commit.
- `comparison.json`: the output of `scripts/compare-ocs.py` for the baseline run files and these run files. It contains each benchmark.

## Notes

- Do not compare stub results with https results. The modes measure different work.
- Each mode ran on its own host.
- These results replace the results from 2026-12-28, which used the Cargo release defaults and the system allocator.
