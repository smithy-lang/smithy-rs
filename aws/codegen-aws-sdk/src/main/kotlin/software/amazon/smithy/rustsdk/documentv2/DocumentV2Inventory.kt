/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.documentv2

import software.amazon.smithy.model.node.ArrayNode
import software.amazon.smithy.model.node.ExpectationNotMetException
import software.amazon.smithy.model.node.Node
import software.amazon.smithy.model.node.ObjectNode
import software.amazon.smithy.model.shapes.ShapeId

/*
 * The inventory of members whose generated Rust type holds documents directly, for one SDK crate (a projection) or
 * for the whole SDK.
 *
 * The frozen `DocumentV2` compatibility baseline is an inventory of the last SDK release before `DocumentV2`-only
 * members, with provenance: members it lists keep the side-by-side `Document` and `DocumentV2` API, and members it
 * doesn't list use `DocumentV2` only. Member keys and path fingerprints identify members across model updates;
 * everything else is a review aid.
 *
 * `toNode` output is canonical: lists are sorted and object members are written in a fixed order, so
 * [DocumentV2InventoryJson.print] gives the same bytes for the same inventory.
 */

/** How a member that holds documents directly is generated. */
enum class DocumentV2Lane(val value: String) {
    /**
     * The member keeps its `Document` API. Clients that use schema serde also give it a `DocumentV2` companion or an
     * additive union variant.
     */
    SIDE_BY_SIDE("sideBySide"),

    /** The member holds `DocumentV2` in its normal field, accessors, and builder methods, or in its union variant. */
    V2_ONLY("v2Only"),
    ;

    companion object {
        fun from(value: String): DocumentV2Lane =
            entries.firstOrNull { it.value == value }
                ?: throw ExpectationNotMetException("unknown lane `$value`", Node.from(value))
    }
}

/** The normalized operation shape that holds a member. */
enum class DocumentV2OperationRole(val value: String) {
    INPUT("input"),
    OUTPUT("output"),
    ;

    companion object {
        fun from(value: String): DocumentV2OperationRole =
            entries.firstOrNull { it.value == value }
                ?: throw ExpectationNotMetException("unknown operation role `$value`", Node.from(value))
    }
}

/**
 * The stable identity of a member within one SDK crate.
 *
 * A member of an operation's input or output is identified by the operation and the member name, because the
 * normalized input and output shape IDs (`namespace.synthetic#OperationInput`) are internal to code generation.
 * Every other member is identified by its member shape ID, after mixins are flattened.
 */
sealed class DocumentV2MemberKey : Comparable<DocumentV2MemberKey> {
    /** A canonical text form, used to sort keys and to refer to members, such as `member:ns#Shape$member`. */
    abstract val id: String

    data class OperationMember(
        val operation: ShapeId,
        val role: DocumentV2OperationRole,
        val memberName: String,
    ) : DocumentV2MemberKey() {
        override val id: String get() = "operation:$operation:${role.value}:$memberName"

        override fun toNode(): ObjectNode =
            ObjectNode.builder()
                .withMember("kind", "operationMember")
                .withMember("operation", operation.toString())
                .withMember("role", role.value)
                .withMember("member", memberName)
                .build()
    }

    data class ShapeMember(val member: ShapeId) : DocumentV2MemberKey() {
        init {
            require(member.hasMember()) { "`$member` isn't a member shape ID" }
        }

        override val id: String get() = "member:$member"

        override fun toNode(): ObjectNode =
            ObjectNode.builder()
                .withMember("kind", "shapeMember")
                .withMember("member", member.toString())
                .build()
    }

    abstract fun toNode(): ObjectNode

    override fun compareTo(other: DocumentV2MemberKey): Int = id.compareTo(other.id)

    final override fun toString(): String = id

    companion object {
        fun fromNode(node: Node): DocumentV2MemberKey {
            val obj = node.expectObjectNode()
            return when (val kind = obj.expectStringMember("kind").value) {
                "operationMember" ->
                    obj.expectOnly("kind", "operation", "role", "member").let {
                        OperationMember(
                            obj.expectShapeIdMember("operation"),
                            DocumentV2OperationRole.from(obj.expectStringMember("role").value),
                            obj.expectStringMember("member").value,
                        )
                    }

                "shapeMember" ->
                    obj.expectOnly("kind", "member").let { ShapeMember(obj.expectShapeIdMember("member")) }

                else -> throw ExpectationNotMetException("unknown member key kind `$kind`", obj)
            }
        }
    }
}

/** One shape on the path from a member to the documents it holds. */
data class DocumentV2PathStep(
    val kind: Kind,
    val shape: ShapeId,
    /** True for a list or map with the `@sparse` trait. */
    val sparse: Boolean = false,
    /** The target of a map's key. */
    val key: ShapeId? = null,
) {
    enum class Kind(val value: String) {
        DOCUMENT("document"),
        LIST("list"),
        SET("set"),
        MAP("map"),
        ;

        companion object {
            fun from(value: String): Kind =
                entries.firstOrNull { it.value == value }
                    ?: throw ExpectationNotMetException("unknown path step kind `$value`", Node.from(value))
        }
    }

    init {
        require((key != null) == (kind == Kind.MAP)) { "only a map step has a key" }
        require(!sparse || kind == Kind.LIST || kind == Kind.MAP) { "only a list or map step can be sparse" }
    }

    fun toNode(): ObjectNode =
        ObjectNode.builder()
            .withMember("kind", kind.value)
            .withMember("shape", shape.toString())
            .apply { if (sparse) withMember("sparse", true) }
            .apply { key?.also { withMember("key", it.toString()) } }
            .build()

    companion object {
        fun fromNode(node: Node): DocumentV2PathStep {
            val obj = node.expectObjectNode().expectOnly("kind", "shape", "sparse", "key")
            return DocumentV2PathStep(
                Kind.from(obj.expectStringMember("kind").value),
                obj.expectShapeIdMember("shape"),
                obj.getBooleanMemberOrDefault("sparse", false),
                obj.getStringMember("key").map { ShapeId.from(it.value) }.orElse(null),
            )
        }
    }
}

/**
 * The shape of a member's documents: the kind of aggregate that holds the member, and the path from the member's
 * target to the documents. A member whose fingerprint changes needs review before it can change representation.
 */
data class DocumentV2Fingerprint(
    val ownerKind: OwnerKind,
    val path: List<DocumentV2PathStep>,
) {
    enum class OwnerKind(val value: String) {
        STRUCTURE("structure"),
        UNION("union"),
        ;

        companion object {
            fun from(value: String): OwnerKind =
                entries.firstOrNull { it.value == value }
                    ?: throw ExpectationNotMetException("unknown owner kind `$value`", Node.from(value))
        }
    }

    init {
        require(path.isNotEmpty() && path.last().kind == DocumentV2PathStep.Kind.DOCUMENT) {
            "a path ends with its document"
        }
        require(path.dropLast(1).none { it.kind == DocumentV2PathStep.Kind.DOCUMENT }) {
            "only the last step of a path is a document"
        }
    }

    /** The path's kinds, such as `document` or `sparse map<list<document>>`. */
    fun describe(): String =
        path.foldRight("") { step, inner ->
            when (step.kind) {
                DocumentV2PathStep.Kind.DOCUMENT -> "document"
                else -> "${if (step.sparse) "sparse " else ""}${step.kind.value}<$inner>"
            }
        }
}

/** The generated Rust API of a member, as observed when the inventory was collected. */
data class DocumentV2GeneratedApi(
    /** The structure field, or the union variant, as written in Rust source, such as `r#type`. */
    val name: String,
    /** The field's or variant payload's type, such as `Option<Document>`. */
    val type: String,
    /** The `DocumentV2` companion or additive union variant, if the member has one. */
    val v2: Additive? = null,
) {
    data class Additive(
        /** The companion's field and getter, such as `payload_v2`, or the additive variant, such as `JsonV2`. */
        val name: String,
        /** The companion's value type, or the additive variant's payload type. */
        val type: String,
        /** The companion's builder setter, such as `set_payload_v2`. Structure members only. */
        val setter: String? = null,
        /** The companion's builder getter, such as `get_payload_v2`. Structure members only. */
        val getter: String? = null,
        /** The suffix of the additive variant's `as_*` and `is_*` methods, such as `json_v2`. Union members only. */
        val accessor: String? = null,
    )

    fun toNode(ownerKind: DocumentV2Fingerprint.OwnerKind): ObjectNode {
        val nameKey = ownerKind.nameKey()
        return ObjectNode.builder()
            .withMember(nameKey, name)
            .withMember("type", type)
            .apply {
                v2?.also { v2 ->
                    withMember(
                        "v2",
                        ObjectNode.builder()
                            .withMember(nameKey, v2.name)
                            .withMember("type", v2.type)
                            .apply { v2.setter?.also { withMember("setter", it) } }
                            .apply { v2.getter?.also { withMember("getter", it) } }
                            .apply { v2.accessor?.also { withMember("accessor", it) } }
                            .build(),
                    )
                }
            }
            .build()
    }

    companion object {
        fun fromNode(
            node: Node,
            ownerKind: DocumentV2Fingerprint.OwnerKind,
        ): DocumentV2GeneratedApi {
            val nameKey = ownerKind.nameKey()
            val obj = node.expectObjectNode().expectOnly(nameKey, "type", "v2")
            val v2 =
                obj.getObjectMember("v2").map { v2 ->
                    when (ownerKind) {
                        DocumentV2Fingerprint.OwnerKind.STRUCTURE -> v2.expectOnly(nameKey, "type", "setter", "getter")
                        DocumentV2Fingerprint.OwnerKind.UNION -> v2.expectOnly(nameKey, "type", "accessor")
                    }
                    Additive(
                        v2.expectStringMember(nameKey).value,
                        v2.expectStringMember("type").value,
                        v2.getStringMember("setter").map { it.value }.orElse(null),
                        v2.getStringMember("getter").map { it.value }.orElse(null),
                        v2.getStringMember("accessor").map { it.value }.orElse(null),
                    )
                }.orElse(null)
            return DocumentV2GeneratedApi(
                obj.expectStringMember(nameKey).value,
                obj.expectStringMember("type").value,
                v2,
            )
        }

        private fun DocumentV2Fingerprint.OwnerKind.nameKey(): String =
            when (this) {
                DocumentV2Fingerprint.OwnerKind.STRUCTURE -> "field"
                DocumentV2Fingerprint.OwnerKind.UNION -> "variant"
            }
    }
}

/** A member whose generated Rust type holds documents directly. */
data class DocumentV2MemberEntry(
    val key: DocumentV2MemberKey,
    /** The member's container in the transformed model. For operation members this is the normalized shape. */
    val owner: ShapeId,
    /** The modeled input or output shape that an operation member's normalized shape replaced, if there was one. */
    val originalOwner: ShapeId? = null,
    val ownerRole: OwnerRole,
    val fingerprint: DocumentV2Fingerprint,
    val lane: DocumentV2Lane,
    val api: DocumentV2GeneratedApi,
) {
    /** What the member's container is, for reports. */
    enum class OwnerRole(val value: String) {
        INPUT("input"),
        OUTPUT("output"),
        ERROR("error"),
        EVENT("event"),
        TYPE("type"),
        ;

        companion object {
            fun from(value: String): OwnerRole =
                entries.firstOrNull { it.value == value }
                    ?: throw ExpectationNotMetException("unknown owner role `$value`", Node.from(value))
        }
    }

    fun toNode(): ObjectNode =
        ObjectNode.builder()
            .withMember("key", key.toNode())
            .withMember("owner", owner.toString())
            .apply { originalOwner?.also { withMember("originalOwner", it.toString()) } }
            .withMember("ownerRole", ownerRole.value)
            .withMember("ownerKind", fingerprint.ownerKind.value)
            .withMember("path", ArrayNode.fromNodes(fingerprint.path.map { it.toNode() }))
            .withMember("lane", lane.value)
            .withMember("api", api.toNode(fingerprint.ownerKind))
            .build()

    companion object {
        fun fromNode(node: Node): DocumentV2MemberEntry {
            val obj =
                node.expectObjectNode()
                    .expectOnly("key", "owner", "originalOwner", "ownerRole", "ownerKind", "path", "lane", "api")
            val ownerKind = DocumentV2Fingerprint.OwnerKind.from(obj.expectStringMember("ownerKind").value)
            return DocumentV2MemberEntry(
                key = DocumentV2MemberKey.fromNode(obj.expectObjectMember("key")),
                owner = obj.expectShapeIdMember("owner"),
                originalOwner = obj.getStringMember("originalOwner").map { ShapeId.from(it.value) }.orElse(null),
                ownerRole = OwnerRole.from(obj.expectStringMember("ownerRole").value),
                fingerprint =
                    DocumentV2Fingerprint(
                        ownerKind,
                        obj.expectArrayMember("path").map { DocumentV2PathStep.fromNode(it) },
                    ),
                lane = DocumentV2Lane.from(obj.expectStringMember("lane").value),
                api = DocumentV2GeneratedApi.fromNode(obj.expectObjectMember("api"), ownerKind),
            )
        }
    }
}

/** Where an operation's request, response, or errors can hold members that hold documents. */
enum class DocumentV2UseRole(val value: String) {
    /** The input, without its event stream. */
    INPUT("input"),

    /** The output, without its event stream. */
    OUTPUT("output"),

    /** Modeled errors, including service errors and event-stream errors. */
    ERRORS("errors"),

    /** Events in the input's event stream. */
    INPUT_EVENTS("inputEvents"),

    /** Events in the output's event stream. */
    OUTPUT_EVENTS("outputEvents"),
}

/** An operation that can send or receive members that hold documents directly. */
data class DocumentV2OperationEntry(
    val operation: ShapeId,
    /** For each role, the keys of the members it can reach, sorted. Roles that reach none are left out. */
    val uses: Map<DocumentV2UseRole, List<DocumentV2MemberKey>>,
) {
    init {
        require(uses.values.all { it.isNotEmpty() && it == it.sorted().distinct() }) {
            "`$operation` uses must be sorted, distinct, and non-empty"
        }
    }

    fun toNode(): ObjectNode =
        ObjectNode.builder()
            .withMember("id", operation.toString())
            .apply {
                for (role in DocumentV2UseRole.entries) {
                    uses[role]?.also { keys -> withMember(role.value, Node.fromStrings(keys.map { it.id })) }
                }
            }
            .build()

    companion object {
        fun fromNode(
            node: Node,
            keys: Map<String, DocumentV2MemberKey>,
        ): DocumentV2OperationEntry {
            val obj = node.expectObjectNode().expectOnly("id", *DocumentV2UseRole.entries.map { it.value }.toTypedArray())
            val uses =
                DocumentV2UseRole.entries.mapNotNull { role ->
                    obj.getArrayMember(role.value).map { array ->
                        role to
                            array.map { ref ->
                                val id = ref.expectStringNode().value
                                keys[id] ?: throw ExpectationNotMetException("unknown member `$id`", ref)
                            }
                    }.orElse(null)
                }.toMap()
            return DocumentV2OperationEntry(obj.expectShapeIdMember("id"), uses)
        }
    }
}

/** The members of one SDK crate that hold documents directly, and the operations that reach them. */
data class DocumentV2ProjectionInventory(
    /** The crate name, such as `aws-sdk-bedrockagent`. */
    val module: String,
    val service: ShapeId,
    val protocol: ShapeId,
    /** True when the client uses schema serde, which `DocumentV2` companions and union variants require. */
    val schemaSerde: Boolean,
    /** Sorted by key. */
    val members: List<DocumentV2MemberEntry>,
    /** Sorted by operation ID. */
    val operations: List<DocumentV2OperationEntry>,
    /**
     * Structures and unions that hold the members, directly or at any depth, sorted. Normalized operation inputs and
     * outputs are left out: [operations] covers them.
     */
    val shapes: List<ShapeId>,
) {
    init {
        require(members.map { it.key } == members.map { it.key }.sorted().distinct()) {
            "`$module` members must be sorted by key, without duplicates"
        }
        require(operations.map { it.operation } == operations.map { it.operation }.sorted().distinct()) {
            "`$module` operations must be sorted, without duplicates"
        }
        require(shapes == shapes.sorted().distinct()) { "`$module` shapes must be sorted, without duplicates" }
        val keys = members.map { it.key }.toSet()
        require(operations.all { op -> op.uses.values.flatten().all { it in keys } }) {
            "`$module` operations can only refer to its members"
        }
    }

    fun member(key: DocumentV2MemberKey): DocumentV2MemberEntry? = members.firstOrNull { it.key == key }

    fun toNode(): ObjectNode =
        ObjectNode.builder()
            .withMember("module", module)
            .withMember("service", service.toString())
            .withMember("protocol", protocol.toString())
            .withMember("schemaSerde", schemaSerde)
            .withMember("members", ArrayNode.fromNodes(members.map { it.toNode() }))
            .withMember("operations", ArrayNode.fromNodes(operations.map { it.toNode() }))
            .withMember("shapes", Node.fromStrings(shapes.map { it.toString() }))
            .build()

    companion object {
        fun fromNode(node: Node): DocumentV2ProjectionInventory {
            val obj =
                node.expectObjectNode()
                    .expectOnly("module", "service", "protocol", "schemaSerde", "members", "operations", "shapes")
            val members = obj.expectArrayMember("members").map { DocumentV2MemberEntry.fromNode(it) }
            val keys = members.associate { it.key.id to it.key }
            return DocumentV2ProjectionInventory(
                module = obj.expectStringMember("module").value,
                service = obj.expectShapeIdMember("service"),
                protocol = obj.expectShapeIdMember("protocol"),
                schemaSerde = obj.expectBooleanMember("schemaSerde").value,
                members = members,
                operations = obj.expectArrayMember("operations").map { DocumentV2OperationEntry.fromNode(it, keys) },
                shapes = obj.expectArrayMember("shapes").map { ShapeId.from(it.expectStringNode().value) },
            )
        }
    }
}

/** The inventory of a whole SDK build. */
data class DocumentV2Inventory(
    /**
     * Where the models and generator came from, such as the `aws-sdk-rust` release tag and model file hashes. A
     * baseline must have it. Its contents are for review only.
     */
    val provenance: ObjectNode?,
    /** Every crate the build scanned, sorted, including crates without documents. */
    val scannedModules: List<String>,
    /** The crates that have members holding documents, sorted by module. */
    val projections: List<DocumentV2ProjectionInventory>,
) {
    init {
        require(scannedModules == scannedModules.sorted().distinct()) { "scanned modules must be sorted and distinct" }
        require(projections.map { it.module } == projections.map { it.module }.sorted().distinct()) {
            "projections must be sorted by module, without duplicates"
        }
        require(projections.all { it.members.isNotEmpty() }) { "only projections with members are listed" }
        val unscanned = projections.map { it.module } - scannedModules.toSet()
        require(unscanned.isEmpty()) { "projections $unscanned aren't in the scanned modules" }
    }

    fun projection(module: String): DocumentV2ProjectionInventory? = projections.firstOrNull { it.module == module }

    /**
     * Checks that this inventory can be a compatibility baseline: it records its source, and every member keeps the
     * side-by-side API. A member that already uses `DocumentV2` only can't be grandfathered.
     */
    fun validateAsBaseline() {
        if (provenance == null) {
            throw ExpectationNotMetException("a DocumentV2 baseline must record its provenance", Node.objectNode())
        }
        val v2Only =
            projections.flatMap { projection ->
                projection.members.filter { it.lane == DocumentV2Lane.V2_ONLY }.map { "${projection.module} ${it.key}" }
            }
        if (v2Only.isNotEmpty()) {
            throw ExpectationNotMetException(
                "a DocumentV2 baseline can only list side-by-side members, but these use DocumentV2 only: " +
                    v2Only.joinToString(", "),
                Node.objectNode(),
            )
        }
    }

    fun toNode(): ObjectNode =
        ObjectNode.builder()
            .withMember("schemaVersion", SCHEMA_VERSION)
            .apply { provenance?.also { withMember("provenance", it) } }
            .withMember("scannedModules", Node.fromStrings(scannedModules))
            .withMember("projections", ArrayNode.fromNodes(projections.map { it.toNode() }))
            .build()

    companion object {
        const val SCHEMA_VERSION = 1

        fun fromNode(node: Node): DocumentV2Inventory {
            val obj = node.expectObjectNode().expectOnly("schemaVersion", "provenance", "scannedModules", "projections")
            val version = obj.expectNumberMember("schemaVersion").value.toInt()
            if (version != SCHEMA_VERSION) {
                throw ExpectationNotMetException(
                    "unsupported DocumentV2 inventory schema version $version; expected $SCHEMA_VERSION",
                    obj,
                )
            }
            return DocumentV2Inventory(
                provenance = obj.getObjectMember("provenance").orElse(null),
                scannedModules = obj.expectArrayMember("scannedModules").map { it.expectStringNode().value },
                projections = obj.expectArrayMember("projections").map { DocumentV2ProjectionInventory.fromNode(it) },
            )
        }

        /**
         * Combines the inventories of each projection of one SDK build. Throws when two projections have the same
         * module.
         */
        fun merge(
            projections: Collection<DocumentV2ProjectionInventory>,
            provenance: ObjectNode?,
        ): DocumentV2Inventory {
            val duplicates = projections.groupBy { it.module }.filterValues { it.size > 1 }.keys
            require(duplicates.isEmpty()) { "more than one projection has module ${duplicates.sorted()}" }
            return DocumentV2Inventory(
                provenance = provenance,
                scannedModules = projections.map { it.module }.sorted(),
                projections = projections.filter { it.members.isNotEmpty() }.sortedBy { it.module },
            )
        }
    }
}

/** Reads and writes inventory files. */
object DocumentV2InventoryJson {
    /** Prints [node] as indented JSON with a trailing newline. */
    fun print(node: Node): String = Node.prettyPrintJson(node, "  ") + "\n"

    fun parse(
        text: String,
        filename: String,
    ): Node = Node.parse(text, filename)
}

private fun ObjectNode.expectOnly(vararg allowed: String): ObjectNode = expectNoAdditionalProperties(allowed.toList())

private fun ObjectNode.expectShapeIdMember(name: String): ShapeId {
    val value = expectStringMember(name)
    return try {
        ShapeId.from(value.value)
    } catch (e: Exception) {
        throw ExpectationNotMetException("`$name` must be a shape ID: ${e.message}", value)
    }
}
