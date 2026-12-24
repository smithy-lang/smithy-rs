# Bare-metal results, 2026-12-24

These results compare two versions of the AWS SDK for Rust with the same benchmark.

| | |
|---|---|
| Baseline | smithy-rs commit `3913f6112` (2026-02-01) |
| Current | smithy-rs commit `f788ba703` (2026-12-23) |
| Metric | operations per CPU second, geometric mean of 71 benchmarks |
| Samples | 3 for each side, interleaved, each in a new process. The tables use the median for each benchmark. |
| Region, OS | us-east-1, Amazon Linux 2023 |
| Toolchain | rustc 1.94.1 |

## Overall

| Instance | Mode | Baseline | Current | Change | CPU time per operation |
|---|---|---:|---:|---:|---:|
| `m7i.metal-24xl` | stub | 12,013 | 16,957 | +41.15% | 29.2% less |
| `m7i.metal-24xl` | https | 8,164 | 10,631 | +30.23% | 23.2% less |
| `m7g.metal` | stub | 11,200 | 17,155 | +53.17% | 34.7% less |
| `m7g.metal` | https | 5,889 | 7,708 | +30.9% | 23.6% less |

## `m7i.metal-24xl`

Intel Xeon Platinum 8488C, governor `performance`, turbo off.

| Protocol | Benchmarks | stub baseline | stub current | Change | https baseline | https current | Change |
|---|---:|---:|---:|---:|---:|---:|---:|
| AwsJson10 | 22 | 13,190 | 18,555 | +40.68% | 9,114 | 11,864 | +30.17% |
| RpcV2Cbor | 19 | 12,532 | 17,807 | +42.1% | 8,790 | 11,536 | +31.24% |
| AwsQuery | 10 | 8,617 | 11,465 | +33.06% | 6,426 | 8,109 | +26.18% |
| RestJson1 | 10 | 12,254 | 17,915 | +46.2% | 7,597 | 10,136 | +33.42% |
| RestXml | 10 | 12,339 | 17,745 | +43.82% | 7,600 | 9,835 | +29.41% |

## `m7g.metal`

Graviton3; the host has no governor or turbo controls.

| Protocol | Benchmarks | stub baseline | stub current | Change | https baseline | https current | Change |
|---|---:|---:|---:|---:|---:|---:|---:|
| AwsJson10 | 22 | 12,512 | 18,763 | +49.96% | 6,539 | 8,403 | +28.5% |
| RpcV2Cbor | 19 | 11,965 | 18,207 | +52.18% | 6,343 | 8,461 | +33.39% |
| AwsQuery | 10 | 8,426 | 12,461 | +47.89% | 4,944 | 6,457 | +30.61% |
| RestJson1 | 10 | 10,720 | 17,345 | +61.8% | 5,342 | 6,985 | +30.75% |
| RestXml | 10 | 10,751 | 17,129 | +59.33% | 5,331 | 7,038 | +32.03% |

## Files

Each `<instance>/<mode>/` directory contains:

- `baseline/sample*.json` and `current/sample*.json`: the run files from the harness.
- `comparison.json`: the output of `scripts/compare-ocs.py` for these run files.

## Notes

- Do not compare stub results with https results. The modes measure different work.
- The benchmark sources were not committed when these runs were made. The two sides used the same benchmark sources (`harness_hash` `470589856c179bb2`).
- The dial9 traces from these runs are not in the repository.
