# Benchmarks

`model.rs` measures these operations on the SQS, S3, and EC2 models from
`aws/sdk/aws-models`:

- `parse`: `Model::from_json_slice` from in-memory bytes. This includes
  assembly, prelude injection, and `StructuralV1` validation, but not file I/O.
- `write`: compact, insertion-ordered `AstWriter::write` into a reused,
  pre-sized `Vec<u8>`.
- `service_closure`: a `Walker` over every shape and member reachable from the
  model's service, following all relationships.

`idl.rs` loads the same three models as Smithy IDL (see [Smithy IDL](#smithy-idl)).

There is no pass/fail threshold. Compare new results against this baseline on
the same machine class and fixture commit.

## Running

From `rust-runtime/aws-smithy-lang`:

```bash
taskset -c 2 cargo bench --bench model -- --warm-up-time 2 --measurement-time 5 --noplot
```

## Baseline

- Machine: Intel Xeon Platinum 8259CL @ 2.50GHz, 16 vCPUs, pinned to one core
  with `taskset`.
- Toolchain: rustc 1.94.1, `bench` profile.
- Fixture commit: `f45327599b` (last change to the three model files).
- Crate commit: `a43c245d7`, plus the uncommitted benchmark.

Times are criterion medians.

| Model | Input size |             `parse` | `write` | `service_closure` |
| ----- | ---------: | ------------------: | ------: | ----------------: |
| SQS   |     272 KB | 2.54 ms (102 MiB/s) | 0.35 ms |           0.13 ms |
| S3    |    2.98 MB | 22.6 ms (126 MiB/s) | 3.57 ms |           1.02 ms |
| EC2   |    6.35 MB | 109.3 ms (55 MiB/s) | 9.65 ms |           8.95 ms |

Note: EC2 parses at roughly half the throughput (MiB/s) of S3 because it is
denser, not because of an EC2-specific bottleneck. Profiling found no hotspot
unique to EC2 and nothing that grows faster than the model:

| Model | Shapes + members per MB | Traits per MB | Whitespace | Documentation text |
| ----- | ----------------------: | ------------: | ---------: | -----------------: |
| S3    |                     924 |         1,457 |        43% |                40% |
| EC2   |                   2,729 |         4,736 |        29% |                34% |

Most of S3's bytes are whitespace and documentation strings, which serde_json
scans at about 1 GB/s. EC2's bytes are mostly structure, and each shape, member,
and trait costs several allocations. Per shape or member, EC2 is cheaper than S3
(5.9 µs vs 8.1 µs, 41 vs 54 allocations), but it makes 113 allocations per KB
versus S3's 50. Plain `serde_json::Value` parsing shows the same input effect
(322 MiB/s for S3, 223 MiB/s for EC2). Allocation and deallocation are 29% (S3)
to 35% (EC2) of parse samples, and `parse` includes dropping the model (3.2 ms
for S3, 16.6 ms for EC2). Reducing per-member and per-trait allocations would
improve throughput for every model.

## Knowledge-index baseline

Same machine, toolchain, and fixture commit as above; crate commit `1cb221fdd`
plus the uncommitted knowledge indexes. Measured with
`--warm-up-time 1 --measurement-time 3`.

| Model | `relationship_index_build` | `contained_operations` | `incoming_relationships` | `input_bindings` | `parent_chain` |
| ----- | -------------------------: | ---------------------: | -----------------------: | ---------------: | -------------: |
| SQS   |                    0.26 ms |                 3.2 µs |                  0.66 µs |          0.10 µs |         1.7 µs |
| S3    |                    1.31 ms |                15.1 µs |                  0.68 µs |          0.11 µs |         7.8 µs |
| EC2   |                   11.96 ms |               108.3 µs |                  0.68 µs |          0.11 µs |        37.1 µs |

`service_closure` was re-measured in the same run at 0.13 ms, 1.02 ms, and 10.06
ms.

## PR review baseline

Same machine and fixture commit; crate commit `ec0520942` plus the uncommitted
owned shape model, `ModelAssembler`, per-node source locations, and
insertion-ordered writer. Measured with `--warm-up-time 1 --measurement-time 3`.

| Model |  `parse` | `write` | `service_closure` | `relationship_index_build` |
| ----- | -------: | ------: | ----------------: | -------------------------: |
| SQS   |  2.64 ms | 0.26 ms |           0.13 ms |                    0.27 ms |
| S3    |  24.9 ms | 2.56 ms |           1.04 ms |                    1.35 ms |
| EC2   | 116.2 ms | 8.94 ms |           9.34 ms |                   11.57 ms |

Recording a source location for every nested trait and metadata value initially
cost up to 25% of S3's parse time. Each node tree now shares one table of JSON
Pointers, and scalars need no table, which brings `parse` back within a few
percent of the previous run on this machine (2.61 ms, 23.8 ms, and 116 ms
measured before the change). `write` is faster because the default output no
longer sorts.

`shape_id` and `trait_lookup/s3` measure the representation questions raised in
review:

| Benchmark                                                             |   Time |
| --------------------------------------------------------------------- | -----: |
| `shape_id/parse` (`ShapeId::new`)                                     | 127 ns |
| `shape_id/from_parts`                                                 | 154 ns |
| `shape_id/with_member`                                                |  63 ns |
| `shape_id/namespace`                                                  | 2.0 ns |
| `trait_lookup/s3/shape_id` (`has_trait` on every S3 shape and member) | 158 µs |
| `trait_lookup/s3/str`                                                 | 155 µs |

Building an ID from parts costs one allocation, about 20% more than parsing
because the absolute string is assembled first. Looking a trait up by `ShapeId`
or by `&str` costs the same: both hash the absolute ID.

## Line and column positions

Same machine and fixture commit. "Before" is the PR review baseline code above,
re-measured immediately before adding line and column positions; "after" adds
them. Measured with `--warm-up-time 2 --measurement-time 5`.

| Model | `parse` before | `parse` after | Change | Allocations before → after | Retained before → after |
| ----- | -------------: | ------------: | -----: | -------------------------: | ----------------------: |
| SQS   |        2.64 ms |       2.71 ms |    +3% |            17,921 → 12,278 |       0.9 MiB → 1.0 MiB |
| S3    |        25.2 ms |       26.1 ms |    +4% |          149,021 → 109,716 |     11.4 MiB → 11.8 MiB |
| EC2   |       114.4 ms |      106.1 ms |    −7% |          716,455 → 459,097 |     24.9 MiB → 29.4 MiB |

Every value in a shape, including its members, references, and trait values,
now shares one location table per shape instead of one allocation per member
and one table per trait. That removes about a third of EC2's allocations, which
outweighs the cost of computing positions. The table also records structural
values such as targets, so retained memory grows. `write`, `service_closure`,
and `relationship_index_build` are unchanged.

## Smithy IDL

`idl.rs` renders each JSON model as equivalent IDL with the test-support converter
`tests/support/to_idl.rs`, and checks that every rendering assembles to a model equivalent to
the JSON one before measuring. The rendering uses `///` documentation, relative shape IDs,
omitted annotation-trait values, and `= value` assignments, so it is smaller than the JSON
(for S3, 1.8 MiB versus 2.8 MiB). `tests/idl_corpus.rs` applies the same check to every model
in `aws/sdk/aws-models`.

- `parse/json` and `parse/idl`: one input loaded and validated, as in `parse` above. Both run
  in the same binary, under the same counting allocator.
- `assemble/idl_64_files`: each namespace's shapes dealt round-robin into 64 IDL files, so
  most relative references resolve across files.
- `assemble/mixed`: shapes alternated between an IDL file and a JSON AST document.
- `strings`: a synthetic 0.3 MiB file of nested metadata objects, documentation comments,
  text blocks, and list traits.
- `syntax_error/early` and `syntax_error/late`: the S3 IDL with a syntax error inserted 1%
  and 99% of the way through.

```bash
taskset -c 2 cargo bench --bench idl -- --warm-up-time 1 --measurement-time 3 --noplot
```

Same machine, toolchain, and fixture commit as above; crate commit `5130265fc` plus the
uncommitted IDL changes. Times are criterion medians; throughput is per input byte, so it is
not directly comparable between representations.

| Model | `parse/json` | `parse/idl` | `assemble/idl_64_files` | `assemble/mixed` |
| ----- | -----------: | ----------: | ----------------------: | ---------------: |
| SQS   |      2.82 ms |     5.05 ms |                 5.41 ms |          4.24 ms |
| S3    |      29.1 ms |     54.9 ms |                 54.2 ms |          38.4 ms |
| EC2   |     115.3 ms |    173.6 ms |                167.5 ms |         145.7 ms |

| Benchmark            |    Time |
| -------------------- | ------: |
| `strings`            | 31.6 ms |
| `syntax_error/early` | 2.15 ms |
| `syntax_error/late`  | 28.0 ms |

Loading IDL takes 1.5–1.9× as long as loading the equivalent JSON. Spreading a model over
64 files costs nothing extra: the declaration index is built once, and lookups are hash
probes. A syntax error stops parsing, so an early error costs mostly UTF-8 validation and
line indexing.

The memory report (printed once by the benchmark) counts every allocation while loading
once, including dropping temporary data:

| Model | Input |   Bytes | Allocations | Allocated | Peak live | Retained |
| ----- | ----- | ------: | ----------: | --------: | --------: | -------: |
| SQS   | JSON  | 0.3 MiB |      12,279 |   2.6 MiB |   1.2 MiB |  1.0 MiB |
| SQS   | IDL   | 0.2 MiB |      24,540 |   4.3 MiB |   2.1 MiB |  1.0 MiB |
| S3    | JSON  | 2.8 MiB |     109,717 |  23.4 MiB |  12.6 MiB | 11.8 MiB |
| S3    | IDL   | 1.8 MiB |     252,326 |  40.8 MiB |  21.7 MiB | 11.4 MiB |
| EC2   | JSON  | 6.1 MiB |     459,098 |  84.9 MiB |  35.2 MiB | 29.4 MiB |
| EC2   | IDL   | 3.7 MiB |     820,887 | 128.8 MiB |  59.3 MiB | 29.3 MiB |

The retained model is the same size for both representations, so a loaded `Model` keeps
nothing IDL-specific. IDL peaks at about 1.7× the JSON peak because each file's syntax tree
is kept until the declaration index covering every input is built; JSON streams one shape
at a time. Its peak stays about twice the retained model, so the two-pass parser the design
describes as a fallback is not needed.

The following come from one-off profiling during development, not from the committed
benchmark. With a temporary timer around each phase, EC2 spent about 54 ms parsing and
79 ms lowering through the shared converter, both dominated by allocation (the syntax tree
owns its identifier and shape ID strings). An earlier version spent 52% of `parse/idl/s3`
counting characters for columns, because each lookup rescanned its line from the start,
which is quadratic for long lines such as S3's documentation. Columns on ASCII lines are now
byte differences, and other lines resume from the previous lookup; `parse/idl/s3` went from
177 ms to 55 ms in the same benchmark.

## Runtime schemas

Requires `--features runtime-schema`:

```bash
taskset -c 2 cargo bench --features runtime-schema --bench model -- '^schema/' --warm-up-time 1 --measurement-time 3 --noplot
```

- `schema/all`: `RuntimeSchemaSet::try_from(&model)`, every data shape and
  operation.
- `schema/service`: `RuntimeSchemaSet::builder(&model).for_service(..)`, with the
  model's knowledge index already built.
- `schema/service_cold_knowledge`: the same on a freshly parsed model. Service
  selection originally used the knowledge index, so this included building it;
  it now walks the service's declarations and matches `schema/service`.
- `schema/filtered/{model}/{n}`: `for_service_operations(..)` with the service's
  first `n` operations in service order.
- `schema/operation_lookup`: `RuntimeSchemaSet::operation` plus reading the input
  schema.
- `schema/operation_descriptor`: `RuntimeSchemaSet::operation`, reading every
  `OperationSchema` field (ID, input, output, errors).
- `schema/schema_lookup/{model}/{root,member}`: `RuntimeSchemaSet::schema` for the
  first operation input with members, and for its first member.

Same machine and fixture commit as above, crate commit `052d4dddc` plus the
uncommitted `runtime_schema` module:

| Model | `schema/all` | `schema/service` | `schema/service_cold_knowledge` | `schema/operation_lookup` |
| ----- | -----------: | ---------------: | ------------------------------: | ------------------------: |
| SQS   |      0.13 ms |          0.15 ms |                         0.41 ms |                     42 ns |
| S3    |      1.27 ms |          1.38 ms |                         2.51 ms |                     40 ns |
| EC2   |      8.73 ms |          9.21 ms |                        19.23 ms |                     44 ns |

Building schemas costs about 5–8% of parsing the same model. Service selection
first computed effective errors with `OperationKnowledge::errors_in`, which
walks the service's containment graph once per operation; EC2's 769 operations
made `schema/service` 27.3 ms. Deriving the same errors from the service's
common errors and each operation's own errors brought it to 9.2 ms.

### Shared `OperationSchema` and filtered service scope

Compares the commit before the change (`77cd8e531`) with the change, run back to
back on the same unpinned 16-core x86_64 machine with the command above (no
`taskset`), so absolute numbers differ from the table above:

| Benchmark | Model | Before | After |
| --------- | ----- | -----: | ----: |
| `schema/service` | SQS / S3 / EC2 | 0.16 / 1.37 / 10.62 ms | 0.16 / 1.40 / 10.44 ms |
| `schema/service_cold_knowledge` | SQS / S3 / EC2 | 0.42 / 2.76 / 23.07 ms | 0.17 / 1.41 / 11.22 ms |
| `schema/filtered/1` | SQS / S3 / EC2 | — | 14 / 29 / 213 µs |
| `schema/filtered/10` | SQS / S3 / EC2 | — | 68 / 211 / 319 µs |
| `schema/operation_lookup` | SQS / S3 / EC2 | 43 / 42 / 48 ns | 45 / 45 / 53 ns |
| `schema/operation_descriptor` | SQS / S3 / EC2 | — | 53 / 54 / 58 ns |

Walking the service and resource declarations instead of building the
relationship index halves a service build on a freshly loaded model. Selecting
one EC2 operation costs about 2% of the full service; most of what remains is
finding and sorting the service's 769 contained operations. Lookup is 4–10%
slower because `OperationSchema` holds an `aws_smithy_schema::ShapeId` by value
(four borrowed strings) where the previous descriptor held a reference to the
model's ID.

### Plan and append-only storage

A set is now planned first (selection, trait validation, cycle checks), then materialized
into append-only storage whose slots can be filled after the set is shared; public sets are
still materialized completely before `build` returns. Compares the previous commit
(`cd5ffacab`) with the change, both pinned to one core (`taskset -c 5`) and run twice,
alternating, on the same 16-core x86_64 machine:

| Benchmark | Model | Before | After |
| --------- | ----- | -----: | ----: |
| `schema/all` | SQS / S3 / EC2 | 131 µs / 1.31 / 9.4–10.1 ms | 133 µs / 1.18–1.20 / 8.3–8.7 ms |
| `schema/service` | SQS / S3 / EC2 | 161 µs / 1.38 / 10.0–11.8 ms | 162 µs / 1.26 / 8.6–8.8 ms |
| `schema/operation_lookup` | SQS / S3 / EC2 | 45–46 / 44–46 / 51 ns | 47–48 / 46 / 49–51 ns |
| `schema/schema_lookup/root` | SQS / S3 / EC2 | 36 / 36 / 37–39 ns | 42 / 45–46 / 46–47 ns |
| `schema/schema_lookup/member` | SQS / S3 / EC2 | 42–43 / 44 / 41–42 ns | 62 / 66–67 / 66–68 ns |

Building no longer inserts every root and member ID into a hash map, which pays for the
plan and the slots. `schema` instead finds a root with the model's own lookup and a table
from model position to plan index, then a member by comparing names (up to 8 members) or
hashing the member name in the model: one more step than the removed map, so root lookups
are about 6–9 ns slower and member lookups about 22 ns. Operation lookup, the request
path, is unchanged. The plan takes 24 bytes per root, 16 per member, 72 per operation
plus its errors, and 4 per model shape, about 0.34 MB for EC2 (4,041 roots, 10,259
members, 769 operations, 4,951 shapes), less than the removed map of 14,300 IDs.

### Lazy materialization

`Materialization::Lazy` sets, built with `for_service`, measured on the same machine pinned to
one core (`taskset -c 5`), except the threaded `contended_*` cases, which run unpinned. The
eager `schema/service` from the same run is the comparison:

| Benchmark | SQS | S3 | EC2 |
| --------- | --: | -: | --: |
| `schema/service` (eager) | 162 µs | 1.30 ms | 8.97 ms |
| `schema/service_plan` (lazy, nothing built) | 93 µs | 0.64 ms | 4.58 ms |
| `schema/materialize_all` (lazy, then everything) | 182 µs | 1.47 ms | 9.71 ms |
| `schema/first_operation/p50` | 4.6 µs | 9.2 µs | 13.5 µs |
| `schema/first_operation/p90` | 7.8 µs | 25.9 µs | 18.4 µs |
| `schema/first_operation/max` | 17.3 µs | 35.4 µs | 169 µs |
| `schema/overlapping_operation` | 2.3 µs | 25.9 µs | 3.9 µs |

`first_operation` ranks the service's operations by how many shapes they reach (with
`Walker`) and measures the median, 90th-percentile, and largest; it measures the lookup
only, after the set is built. `overlapping_operation` is the second operation in service
order after the first. All are well within the design's EC2 targets (100 µs, 250 µs, 1 ms).

A lazy plan costs 51% of an eager EC2 build, above the provisional 35% target: selection,
trait validation, and cycle checks are half the work, and allocation the other half. In the
profile, hashing shape IDs (selection and model lookups) is the largest part of planning,
then trait decoding. `materialize_all` after a lazy build costs 1.08–1.14 times an eager
build, within the 1.5 times target, because it decodes traits a second time and builds
members by searching rather than in the planner's order.

First lookups contending on one lock, EC2, including spawning the threads (unpinned):

| Threads | `contended_same` | `contended_distinct` |
| ------: | ---------------: | -------------------: |
| 2 | 86 µs | 112 µs |
| 4 | 118 µs | 153 µs |
| 8 | 184 µs | 237 µs |

Threads asking for the same operation wait for one build and then share it; threads asking
for different ones are serialized by the lock, so the time grows with their total work.

### Positional planning

Selection now hashes each reference once, to find its model position, and indexes dense
tables by position afterwards (previously it hashed shape IDs into an `IndexMap` of
selected roots and looked each member target up again while planning). A lazy plan no
longer keeps the trait facts that only an eager build reuses. Same machine, pinned, two
runs:

| Benchmark | Model | Phase 3 | Now |
| --------- | ----- | ------: | --: |
| `schema/all` | SQS / S3 / EC2 | 136 µs / 1.19 / 8.34 ms | 97 µs / 1.00 / 6.1–6.5 ms |
| `schema/service` | SQS / S3 / EC2 | 162 µs / 1.30 / 8.97 ms | 113 µs / 1.03 / 6.7–7.6 ms |
| `schema/service_plan` | SQS / S3 / EC2 | 93 µs / 0.64 / 4.58 ms | 46 µs / 0.37 / 2.57–2.81 ms |
| `schema/materialize_all` | SQS / S3 / EC2 | 182 µs / 1.47 / 9.71 ms | 129 µs / 1.22 / 7.6–8.2 ms |
| `schema/first_operation` EC2 | p50 / p90 / max | 13.5 / 18.4 / 169 µs | 11.3 / 16.9 / 166 µs |

The EC2 lazy plan is now 38–42% of an eager service build (target 35%); what remains is
trait decoding, hashing to find model positions, and the model lookups behind them, each
needed to validate. A test of the prefix of applied trait IDs before matching them made no
measurable difference and was not kept. `materialize_all` is 1.1–1.2 times an eager build.
Warm lookups are unchanged: `operation_lookup` 46–51 ns, `operation_descriptor` 54–59 ns,
`schema_lookup` roots 42–44 ns and members 64–67 ns.

### Memory

`benches/schema_memory.rs` installs a counting allocator (so it is a separate binary from
`model.rs`) and prints allocations, allocated bytes, peak live bytes, and retained bytes for
each step:

```text
cargo bench -p aws-smithy-lang --features runtime-schema --bench schema_memory
```

EC2 (S3 and SQS are proportionally smaller; the binary prints all three):

| Case | Schemas | Allocations | Peak | Retained |
| ---- | ------: | ----------: | ---: | -------: |
| model | – | 459,098 | 35.20 MiB | 29.38 MiB |
| eager all shapes | 15,069 | 17,536 | 7.66 MiB | 5.66 MiB |
| eager service | 15,069 | 17,540 | 7.66 MiB | 5.66 MiB |
| lazy service, nothing built | 0 | 69 | 0.94 MiB | 367.5 KiB |
| lazy, 1 operation selected | 0 | 31 | 51.0 KiB | 20.0 KiB |
| first operation, p50 / p90 / max | 33 / 44 / 630 | 47 / 61 / 749 | – | 12.0 / 15.9 / 229.7 KiB |
| 10 consecutive / spread operations | 231 / 327 | 321 / 423 | – | 83.4 / 118.9 KiB |
| lazy service, then everything | 15,069 | 17,541 | 5.66 MiB | 5.66 MiB |
| 10 lazy build/use/drop cycles | – | 175,410 | 5.66 MiB | 0 |

A lazy set that has built everything retains exactly what an eager one does (the gate is
at most 15% more), and builds the same 15,069 schemas. Its plan retains 367.5 KiB before
anything is built, against 5.66 MiB for an eager set, and an eager build peaks 2 MiB above
what it retains, from the planner's facts. `size_of::<OperationSchema>()` is 96 bytes; it is
built by value and never allocated. Repeated cycles retain nothing.

#### Trait retention

Fallback trait maps (smithy-rs#5096 L2) for an eager service set, against `89b833344`,
which kept no fallback traits. Each schema with retained traits has one map: a boxed
40-byte `LazyLock<TraitMap>` and an exact slice of 72-byte entries, plus each document's
own allocations. The IDs share the model's interned `Arc<str>`s, so they allocate nothing.

| Model | No fallback traits | `SchemaDefaults` (default) | Defaults + `@documentation` | `All` but `@documentation` | `All` |
| ----- | -----------------: | -------------------------: | --------------------------: | -------------------------: | ----: |
| SQS | 128.7 KiB | 150.8 KiB (+17%) | 277.3 KiB | 161.1 KiB | 285.0 KiB (2.2×) |
| S3 | 970.6 KiB | 1.04 MiB (+10%) | 1.85 MiB | 1.08 MiB | 1.91 MiB (2.0×) |
| EC2 | 5.66 MiB | 5.81 MiB (+2.7%) | 8.75 MiB | 6.93 MiB | 9.53 MiB (1.7×) |

EC2 allocations grow from 17,540 to 19,221 with the defaults, to 41,466 with `All` but
`@documentation` (`omit_trait`), and to 60,083 with `All`. `@documentation` accounts for most
of what `All` adds; in EC2, most of the rest is `aws.protocols#ec2QueryName` on 5,621
members. A lazy set that builds everything still retains what an eager one does, and
repeated build/use/drop cycles retain nothing.

Build time, `schema/service`, `schema/service_all_but_documentation`, and
`schema/service_all_traits` (pinned to one core, as in [Runtime schemas](#runtime-schemas);
medians):

| Model | No fallback traits | `SchemaDefaults` (default) | `All` but `@documentation` | `All` |
| ----- | -----------------: | -------------------------: | -------------------------: | ----: |
| SQS | 116.9 µs | 147.7 µs (+26%) | 185.5 µs | 241.3 µs |
| S3 | 1.03 ms | 1.29 ms (+25%) | 1.44 ms | 2.10 ms |
| EC2 | 6.90 ms | 7.70 ms (+12%) | 12.4 ms | 17.46 ms |

The `All` but `@documentation` column was measured in a later run, in which the other two
L2 columns came within 1% for SQS and S3; EC2 varies more between runs, from 7.7 to 8.4 ms
for the defaults.

The cost is the maps' allocations, not deciding what to retain: with retention switched off
in an experiment, the same build measured 108 µs (SQS) and 1.05 ms (S3). SQS's 92 maps add
about 314 allocations, from two per map plus the strings and `HashMap`s of their documents,
and the benchmark frees them again in each iteration. Setting dedicated fields on every
root rather than only on structures and unions costs nothing measurable.

### Compile time and size

Release `libaws_smithy_lang.rlib`, `cd5ffacab` → now: with `runtime-schema` 8,723,562 →
8,804,230 bytes (+80.7 KB, under the 100 KiB gate; the Phase 2 overrun of +139 KB is gone),
without it 8,330,126 → 8,330,502. Of the growth, 9.4 KB is code in `runtime_schema` symbols;
other `aws_smithy_lang` code grows 11.8 KB and inlined dependency code shrinks 10.9 KB, so
most of it is crate metadata.

Rebuilding only `aws-smithy-lang` (dependencies built, `lib.rs` touched, median of five):
release 7.79 → 7.75 s, `cargo check` 0.77 → 0.80 s (+4%), and a debug incremental rebuild
after editing the materializer (`build.rs` before) 1.20 → 1.25 s (+4%, within the 5% gate).
