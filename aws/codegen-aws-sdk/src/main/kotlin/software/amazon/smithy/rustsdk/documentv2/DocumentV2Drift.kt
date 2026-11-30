/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.documentv2

/**
 * The differences between a frozen `DocumentV2` compatibility baseline and the inventory of a current SDK build.
 *
 * A baseline member that still exists with the same fingerprint keeps the side-by-side API. A member that the
 * baseline doesn't list uses `DocumentV2` only, and a baseline member that no longer exists stays in the baseline as
 * a tombstone, so that reintroducing it restores the side-by-side API. [Kind.failure] findings need review before
 * the build can be released.
 */
data class DocumentV2Drift(
    val findings: List<Finding>,
    /** For each crate in both inventories, the number of baseline members that keep the side-by-side API. */
    val unchanged: Map<String, Int>,
) {
    enum class Kind(val failure: Boolean) {
        /** A baseline member's path to its documents changed, so its compatibility API can't be kept as is. */
        PATH_CHANGED(true),

        /** A crate's protocol changed. */
        PROTOCOL_CHANGED(true),

        /** A baseline member uses `DocumentV2` only, which removes its `Document` API. */
        LOST_COMPATIBILITY(true),

        /** A crate has members that use `DocumentV2` only, but it doesn't use schema serde, which they require. */
        REQUIRES_SCHEMA_SERDE(true),

        /** A member that isn't in the baseline. It uses `DocumentV2` only. */
        ADDED(false),

        /** A baseline member that no longer exists. Its baseline entry remains as a tombstone. */
        REMOVED(false),

        /** A crate's service shape ID changed. Members are still matched by their keys. */
        SERVICE_CHANGED(false),

        /** A baseline crate that the current build didn't scan, such as one left out of `aws.services`. */
        NOT_SCANNED(false),
    }

    data class Finding(
        val kind: Kind,
        val module: String,
        val key: DocumentV2MemberKey? = null,
        val detail: String,
    )

    val failures: List<Finding> get() = findings.filter { it.kind.failure }

    fun findings(kind: Kind): List<Finding> = findings.filter { it.kind == kind }

    companion object {
        fun compare(
            baseline: DocumentV2Inventory,
            current: DocumentV2Inventory,
        ): DocumentV2Drift {
            val findings = mutableListOf<Finding>()
            val unchanged = mutableMapOf<String, Int>()
            val modules = (baseline.projections.map { it.module } + current.projections.map { it.module }).toSortedSet()
            for (module in modules) {
                val old = baseline.projection(module)
                val new = current.projection(module)
                when {
                    old != null && new == null ->
                        if (module in current.scannedModules) {
                            old.members.forEach { findings += removed(module, it) }
                        } else {
                            findings += Finding(Kind.NOT_SCANNED, module, detail = "not in the current build")
                        }

                    old == null && new != null -> {
                        val crate =
                            if (module in baseline.scannedModules) {
                                "a crate that had no documents at the baseline"
                            } else {
                                "a crate that the baseline didn't scan"
                            }
                        new.members.forEach { findings += added(module, it, "in $crate") }
                        requireSchemaSerde(new, new.members.size)?.also { findings += it }
                    }

                    old != null && new != null -> {
                        compareProjections(old, new, findings)
                        unchanged[module] =
                            old.members.count { member ->
                                new.member(member.key)?.let {
                                    it.fingerprint == member.fingerprint && it.lane == DocumentV2Lane.SIDE_BY_SIDE
                                } == true
                            }
                    }
                }
            }
            return DocumentV2Drift(findings, unchanged)
        }

        private fun compareProjections(
            old: DocumentV2ProjectionInventory,
            new: DocumentV2ProjectionInventory,
            findings: MutableList<Finding>,
        ) {
            val module = old.module
            if (old.protocol != new.protocol) {
                findings += Finding(Kind.PROTOCOL_CHANGED, module, detail = "`${old.protocol}` is now `${new.protocol}`")
            }
            if (old.service != new.service) {
                findings += Finding(Kind.SERVICE_CHANGED, module, detail = "`${old.service}` is now `${new.service}`")
            }
            val keys = (old.members.map { it.key } + new.members.map { it.key }).toSortedSet()
            var added = 0
            for (key in keys) {
                val was = old.member(key)
                val now = new.member(key)
                when {
                    was != null && now == null -> findings += removed(module, was)
                    was == null && now != null -> {
                        findings += added(module, now, null)
                        added++
                    }

                    was != null && now != null -> {
                        if (was.fingerprint != now.fingerprint) {
                            findings +=
                                Finding(
                                    Kind.PATH_CHANGED,
                                    module,
                                    key,
                                    "was ${was.fingerprint.summary()}, now ${now.fingerprint.summary()}",
                                )
                        } else if (now.lane == DocumentV2Lane.V2_ONLY) {
                            findings +=
                                Finding(
                                    Kind.LOST_COMPATIBILITY,
                                    module,
                                    key,
                                    "uses DocumentV2 only, but the baseline lists it, so it must keep its Document API",
                                )
                        }
                    }
                }
            }
            requireSchemaSerde(new, added)?.also { findings += it }
        }

        private fun added(
            module: String,
            member: DocumentV2MemberEntry,
            context: String?,
        ): Finding {
            val lane =
                when (member.lane) {
                    DocumentV2Lane.V2_ONLY -> "uses DocumentV2 only"
                    DocumentV2Lane.SIDE_BY_SIDE -> "will use DocumentV2 only once the baseline is enforced"
                }
            return Finding(
                Kind.ADDED,
                module,
                member.key,
                listOfNotNull(member.fingerprint.summary(), context, lane).joinToString("; "),
            )
        }

        private fun removed(
            module: String,
            member: DocumentV2MemberEntry,
        ) = Finding(Kind.REMOVED, module, member.key, member.fingerprint.summary())

        private fun requireSchemaSerde(
            projection: DocumentV2ProjectionInventory,
            added: Int,
        ): Finding? =
            if (added > 0 && !projection.schemaSerde) {
                Finding(
                    Kind.REQUIRES_SCHEMA_SERDE,
                    projection.module,
                    detail =
                        "$added members aren't in the baseline, so they use DocumentV2 only, which only clients " +
                            "with schema serde support",
                )
            } else {
                null
            }

        private fun DocumentV2Fingerprint.summary(): String {
            val shapes =
                path.joinToString(" > ") { step -> "`${step.shape}`" + (step.key?.let { " (key `$it`)" } ?: "") }
            return "${ownerKind.value} member, ${describe()} ($shapes)"
        }
    }
}
