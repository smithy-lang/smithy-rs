/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Comparator;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.function.Function;
import java.util.stream.Collectors;
import java.util.stream.Stream;
import software.amazon.smithy.aws.traits.ServiceTrait;
import software.amazon.smithy.model.Model;
import software.amazon.smithy.model.knowledge.BottomUpIndex;
import software.amazon.smithy.model.knowledge.OperationIndex;
import software.amazon.smithy.model.knowledge.PaginatedIndex;
import software.amazon.smithy.model.knowledge.PaginationInfo;
import software.amazon.smithy.model.knowledge.TopDownIndex;
import software.amazon.smithy.model.SourceLocation;
import software.amazon.smithy.model.loader.ModelAssembler;
import software.amazon.smithy.model.loader.Prelude;
import software.amazon.smithy.model.node.ArrayNode;
import software.amazon.smithy.model.node.Node;
import software.amazon.smithy.model.node.ObjectNode;
import software.amazon.smithy.model.pattern.SmithyPattern;
import software.amazon.smithy.model.shapes.EntityShape;
import software.amazon.smithy.model.shapes.MemberShape;
import software.amazon.smithy.model.shapes.ModelSerializer;
import software.amazon.smithy.model.shapes.ServiceShape;
import software.amazon.smithy.model.shapes.Shape;
import software.amazon.smithy.model.shapes.ShapeId;
import software.amazon.smithy.model.traits.DynamicTrait;
import software.amazon.smithy.model.traits.EndpointTrait;
import software.amazon.smithy.model.traits.HttpApiKeyAuthTrait;
import software.amazon.smithy.model.traits.PaginatedTrait;
import software.amazon.smithy.model.traits.Trait;
import software.amazon.smithy.model.traits.TraitFactory;
import software.amazon.smithy.model.validation.Severity;
import software.amazon.smithy.model.validation.ValidatedResult;
import software.amazon.smithy.model.validation.ValidationEvent;
import software.amazon.smithy.waiters.Acceptor;
import software.amazon.smithy.waiters.Matcher;
import software.amazon.smithy.waiters.PathMatcher;
import software.amazon.smithy.waiters.WaitableTrait;
import software.amazon.smithy.waiters.Waiter;

/**
 * Regenerates the expected outcomes for the Java compatibility fixtures.
 *
 * <p>For every fixture in {@code valid/} and {@code invalid/}, records whether Java Smithy
 * accepts it and the IDs of any ERROR or DANGER events. For accepted fixtures, also writes the
 * model as serialized by Java's {@code ModelSerializer} to {@code expected/NAME.json}.
 *
 * <p>For every fixture in {@code knowledge/}, writes the answers of Java's structural knowledge
 * indexes to {@code expected/knowledge/NAME.json}.
 *
 * <p>For every IDL fixture in {@code idl/GROUP/} (a {@code .smithy} file, or a directory of
 * {@code .smithy} and {@code .json} files assembled together), records the IDs of ERROR and
 * DANGER events separately, plus the location and message of the first ERROR event. Fixtures
 * without ERROR events are also written to {@code expected/idl/NAME.json}, and if they have
 * shapes with mixins, how Java resolved them to {@code expected/idl/NAME.mixins.json}.
 *
 * <p>For every case in {@code assembly/} (a directory with a {@code case.json} listing assembler
 * steps), records the outcome and, for accepted cases, the serialized model and the source file
 * of selected shapes, members, and traits. These cover inputs added in code ({@code addShape},
 * {@code addModel}, {@code putMetadata}, {@code addTrait}), which file fixtures cannot express.
 *
 * <p>For every fixture in {@code paginated/} (a {@code .smithy} or {@code .json} file), writes
 * the answer of Java's {@code PaginatedIndex} for every service and operation to
 * {@code expected/paginated/NAME.json}. These fixtures are assembled with full validation and
 * must have no ERROR or DANGER events.
 *
 * <p>For every fixture in {@code waiters/GROUP/} (a {@code .smithy} file), writes to
 * {@code expected/waiters/GROUP/NAME.json} whether Java accepts it (no ERROR event), its ERROR,
 * DANGER, and WARNING events, and every operation's waiters as Java's typed
 * {@code WaitableTrait} decodes them, with defaults applied. These fixtures are assembled with
 * full validation, plus the trait definitions and validators of {@code smithy-waiters}, which
 * {@code discoverModels} finds on the classpath.
 *
 * <p>For every fixture in {@code traits/GROUP/} (a {@code .smithy} file), writes to
 * {@code expected/traits/GROUP/NAME.json} whether Java accepts it (no ERROR or DANGER event),
 * the shapes of its ERROR and DANGER events, and the value of each trait that has a
 * {@code TraitCodec} in this crate, as Java's typed trait class decodes it. These fixtures are
 * assembled with full validation, plus the trait definitions and validators that
 * {@code discoverModels} finds on the classpath, such as {@code aws.api#service} from
 * {@code smithy-aws-traits}.
 *
 * <p>Also writes the {@code smithy.api} prelude that {@code aws-smithy-lang} embeds to
 * {@code src/prelude/prelude-VERSION.json}, three directories above this one.
 *
 * <p>See README.md for how to run this.
 */
public final class Regenerate {
    /** The pinned Smithy version, which every jar on the classpath must have. */
    private static final String VERSION = "1.74.1";
    private static final String GENERATOR = "software.amazon.smithy:smithy-model:" + VERSION;
    /** The IDs of the prelude's own shapes. */
    private static final java.util.Set<ShapeId> PRELUDE_IDS = Model.assembler().assemble().unwrap().getShapeIds();

    public static void main(String[] args) throws Exception {
        Path root = Path.of(args.length > 0 ? args[0] : ".");
        Path expected = root.resolve("expected");
        Files.createDirectories(expected);
        TreeMap<String, Node> outcomes = new TreeMap<>();
        for (String group : List.of("valid", "invalid")) {
            List<Path> fixtures = new ArrayList<>();
            try (Stream<Path> files = Files.list(root.resolve(group))) {
                files.filter(p -> p.toString().endsWith(".json")).sorted().forEach(fixtures::add);
            }
            for (Path fixture : fixtures) {
                String name = group + "/" + fixture.getFileName().toString().replace(".json", "");
                ValidatedResult<Model> result = Model.assembler().addImport(fixture).assemble();
                TreeSet<String> errors = new TreeSet<>();
                for (ValidationEvent event : result.getValidationEvents()) {
                    if (event.getSeverity() == Severity.ERROR || event.getSeverity() == Severity.DANGER) {
                        errors.add(event.getId());
                    }
                }
                boolean accepted = errors.isEmpty() && result.getResult().isPresent();
                outcomes.put(name, ObjectNode.builder()
                        .withMember("accepted", accepted)
                        .withMember("errors", errors.stream().map(Node::from).collect(ArrayNode.collect()))
                        .build());
                if (accepted) {
                    ObjectNode serialized = ModelSerializer.builder().build().serialize(result.unwrap());
                    String file = fixture.getFileName().toString();
                    Files.writeString(expected.resolve(file), Node.prettyPrintJson(serialized) + "\n");
                }
            }
        }
        ObjectNode.Builder document = ObjectNode.builder()
                .withMember("generator", GENERATOR);
        ObjectNode.Builder cases = ObjectNode.builder();
        outcomes.forEach(cases::withMember);
        document.withMember("outcomes", cases.build());
        Files.writeString(expected.resolve("outcomes.json"), Node.prettyPrintJson(document.build()) + "\n");

        Path knowledgeExpected = expected.resolve("knowledge");
        Files.createDirectories(knowledgeExpected);
        List<Path> knowledgeFixtures = new ArrayList<>();
        try (Stream<Path> files = Files.list(root.resolve("knowledge"))) {
            files.filter(p -> p.toString().endsWith(".json")).sorted().forEach(knowledgeFixtures::add);
        }
        for (Path fixture : knowledgeFixtures) {
            // Knowledge fixtures exercise structural edge cases (such as lifecycle operations
            // without identifier bindings) that Java's full validator rejects.
            Model model = Model.assembler().addImport(fixture).disableValidation().assemble().unwrap();
            String file = fixture.getFileName().toString();
            Files.writeString(knowledgeExpected.resolve(file), Node.prettyPrintJson(knowledge(model)) + "\n");
        }

        regenerateIdl(root);
        regenerateAssembly(root);
        regeneratePaginated(root);
        regenerateWaiters(root);
        regenerateTraits(root);
        regeneratePrelude(root);
    }

    /**
     * Writes the prelude as Smithy 2.0 JSON AST: every shape in the prelude namespace, as
     * {@code ModelSerializer} writes it with its prelude shapes.
     */
    private static void regeneratePrelude(Path root) throws Exception {
        Path file = root.resolve("../../../src/prelude").resolve("prelude-" + VERSION + ".json").normalize();
        ObjectNode serialized = ModelSerializer.builder()
                .includePrelude(true)
                .shapeFilter(shape -> shape.getId().getNamespace().equals(Prelude.NAMESPACE))
                .build()
                .serialize(Model.assembler().assemble().unwrap());
        Files.writeString(file, Node.prettyPrintJson(serialized) + "\n");
    }

    private static void regeneratePaginated(Path root) throws Exception {
        Path expected = root.resolve("expected").resolve("paginated");
        Files.createDirectories(expected);
        List<Path> fixtures = new ArrayList<>();
        try (Stream<Path> files = Files.list(root.resolve("paginated"))) {
            files.filter(p -> p.toString().endsWith(".smithy") || p.toString().endsWith(".json"))
                    .sorted()
                    .forEach(fixtures::add);
        }
        for (Path fixture : fixtures) {
            // Full validation, including `PaginatedTraitValidator`: the Rust index matches Java
            // only for valid models. `unwrap` throws on ERROR and DANGER events.
            Model model = Model.assembler().addImport(fixture).assemble().unwrap();
            PaginatedIndex index = PaginatedIndex.of(model);
            // Every pair, so that the Rust test also checks where Java has no answer.
            ObjectNode answers = byId(model.getServiceShapes().stream(), service -> byId(
                    model.getOperationShapes().stream(),
                    operation -> index.getPaginationInfo(service, operation)
                            .map(Regenerate::pagination)
                            .orElse(Node.nullNode())));
            ObjectNode document = ObjectNode.builder()
                    .withMember("generator", GENERATOR)
                    .withMember("pagination", answers)
                    .build();
            String stem = fixture.getFileName().toString().replaceFirst("\\.(smithy|json)$", "");
            Files.writeString(expected.resolve(stem + ".json"), Node.prettyPrintJson(document) + "\n");
        }
    }

    private static Node pagination(PaginationInfo info) {
        PaginatedTrait effective = info.getPaginatedTrait();
        return ObjectNode.builder()
                .withMember("trait", ObjectNode.builder()
                        .withMember("inputToken", optionalString(effective.getInputToken()))
                        .withMember("outputToken", optionalString(effective.getOutputToken()))
                        .withMember("items", optionalString(effective.getItems()))
                        .withMember("pageSize", optionalString(effective.getPageSize()))
                        .build())
                .withMember("input", info.getInput().getId().toString())
                .withMember("output", info.getOutput().getId().toString())
                .withMember("inputTokenMember", info.getInputTokenMember().getId().toString())
                .withMember("outputTokenMemberPath", ids(info.getOutputTokenMemberPath()))
                .withMember("pageSizeMember", optionalString(
                        info.getPageSizeMember().map(member -> member.getId().toString())))
                .withMember("itemsMemberPath", ids(info.getItemsMemberPath()))
                .build();
    }

    private static Node optionalString(Optional<String> value) {
        return value.<Node>map(Node::from).orElse(Node.nullNode());
    }

    private static void regenerateWaiters(Path root) throws Exception {
        for (String group : List.of("valid", "invalid", "differences")) {
            Path expected = root.resolve("expected").resolve("waiters").resolve(group);
            Files.createDirectories(expected);
            List<Path> fixtures = new ArrayList<>();
            try (Stream<Path> files = Files.list(root.resolve("waiters").resolve(group))) {
                files.filter(p -> p.toString().endsWith(".smithy")).sorted().forEach(fixtures::add);
            }
            for (Path fixture : fixtures) {
                ValidatedResult<Model> result = Model.assembler()
                        .discoverModels(Regenerate.class.getClassLoader())
                        .addImport(fixture)
                        .assemble();
                List<ValidationEvent> events = new ArrayList<>();
                for (ValidationEvent event : result.getValidationEvents()) {
                    Severity severity = event.getSeverity();
                    if (severity == Severity.ERROR || severity == Severity.DANGER || severity == Severity.WARNING) {
                        events.add(event);
                    }
                }
                events.sort(Comparator.comparing((ValidationEvent e) -> e.getShapeId().map(Object::toString).orElse(""))
                        .thenComparing(ValidationEvent::getId)
                        .thenComparing(ValidationEvent::getMessage));
                boolean accepted = events.stream().noneMatch(e -> e.getSeverity() == Severity.ERROR);
                ObjectNode document = ObjectNode.builder()
                        .withMember("generator", "software.amazon.smithy:smithy-waiters:" + VERSION)
                        .withMember("accepted", accepted)
                        .withMember("events", events.stream().map(Regenerate::event).collect(ArrayNode.collect()))
                        .withMember("waiters", result.getResult().<Node>map(Regenerate::waitersByOperation)
                                .orElse(Node.nullNode()))
                        .build();
                String stem = fixture.getFileName().toString().replace(".smithy", "");
                Files.writeString(expected.resolve(stem + ".json"), Node.prettyPrintJson(document) + "\n");
            }
        }
    }

    private static Node event(ValidationEvent event) {
        return ObjectNode.builder()
                .withMember("id", event.getId())
                .withMember("severity", event.getSeverity().toString())
                .withMember("shape", event.getShapeId().<Node>map(id -> Node.from(id.toString()))
                        .orElse(Node.nullNode()))
                .withMember("message", event.getMessage())
                .build();
    }

    /** The waiters of every operation, by operation ID, or null for an operation without any. */
    private static Node waitersByOperation(Model model) {
        return byId(model.getOperationShapes().stream(), operation -> operation.getTrait(WaitableTrait.class)
                .<Node>map(Regenerate::waiters)
                .orElse(Node.nullNode()));
    }

    /** The waiters in declaration order, as an array so that JSON readers keep the order. */
    private static Node waiters(WaitableTrait trait) {
        List<Node> waiters = new ArrayList<>();
        for (Map.Entry<String, Waiter> entry : trait.getWaiters().entrySet()) {
            Waiter waiter = entry.getValue();
            waiters.add(ObjectNode.builder()
                    .withMember("name", entry.getKey())
                    .withMember("documentation", optionalString(waiter.getDocumentation()))
                    .withMember("acceptors", waiter.getAcceptors().stream()
                            .map(Regenerate::acceptor)
                            .collect(ArrayNode.collect()))
                    .withMember("minDelay", waiter.getMinDelay())
                    .withMember("maxDelay", waiter.getMaxDelay())
                    .withMember("deprecated", waiter.isDeprecated())
                    .withMember("tags", waiter.getTags().stream().map(Node::from).collect(ArrayNode.collect()))
                    .build());
        }
        return ArrayNode.fromNodes(waiters);
    }

    private static Node acceptor(Acceptor acceptor) {
        Node matcher = acceptor.getMatcher().accept(new Matcher.Visitor<Node>() {
            @Override
            public Node visitOutput(Matcher.OutputMember output) {
                return pathMatcher(output.getValue());
            }

            @Override
            public Node visitInputOutput(Matcher.InputOutputMember inputOutput) {
                return pathMatcher(inputOutput.getValue());
            }

            @Override
            public Node visitSuccess(Matcher.SuccessMember success) {
                return Node.from(success.getValue());
            }

            @Override
            public Node visitErrorType(Matcher.ErrorTypeMember errorType) {
                return Node.from(errorType.getValue());
            }

            @Override
            public Node visitUnknown(Matcher.UnknownMember unknown) {
                // Only in rejected fixtures: an unknown member is a validation error.
                return unknown.getValue();
            }
        });
        return ObjectNode.builder()
                .withMember("state", acceptor.getState().toString())
                .withMember("matcher", ObjectNode.builder()
                        .withMember(acceptor.getMatcher().getMemberName(), matcher)
                        .build())
                .withMember("message", optionalString(acceptor.getMessage()))
                .build();
    }

    private static Node pathMatcher(PathMatcher matcher) {
        return ObjectNode.builder()
                .withMember("path", matcher.getPath())
                .withMember("expected", matcher.getExpected())
                .withMember("comparator", matcher.getComparator().toString())
                .build();
    }

    private static void regenerateTraits(Path root) throws Exception {
        for (String group : List.of("valid", "invalid", "differences")) {
            Path expected = root.resolve("expected").resolve("traits").resolve(group);
            Files.createDirectories(expected);
            List<Path> fixtures = new ArrayList<>();
            try (Stream<Path> files = Files.list(root.resolve("traits").resolve(group))) {
                files.filter(p -> p.toString().endsWith(".smithy")).sorted().forEach(fixtures::add);
            }
            for (Path fixture : fixtures) {
                ValidatedResult<Model> result = Model.assembler()
                        .discoverModels(Regenerate.class.getClassLoader())
                        .addImport(fixture)
                        .assemble();
                TreeSet<String> errors = new TreeSet<>();
                for (ValidationEvent event : result.getValidationEvents()) {
                    Severity severity = event.getSeverity();
                    if (severity == Severity.ERROR || severity == Severity.DANGER) {
                        errors.add(event.getShapeId().map(Object::toString).orElse("") + " " + event.getId());
                    }
                }
                ObjectNode document = ObjectNode.builder()
                        .withMember("generator", GENERATOR)
                        .withMember("accepted", errors.isEmpty())
                        .withMember("errors", errors.stream().map(Node::from).collect(ArrayNode.collect()))
                        .withMember("traits", result.getResult().<Node>map(Regenerate::decodedTraits)
                                .orElse(Node.nullNode()))
                        .build();
                String stem = fixture.getFileName().toString().replace(".smithy", "");
                Files.writeString(expected.resolve(stem + ".json"), Node.prettyPrintJson(document) + "\n");
            }
        }
    }

    /**
     * The decoded value of each trait that has a {@code TraitCodec} in this crate, by trait ID,
     * for every non-prelude shape that has one, by shape ID.
     */
    private static ObjectNode decodedTraits(Model model) {
        TreeMap<String, Node> shapes = new TreeMap<>();
        for (Shape shape : model.toSet()) {
            if (PRELUDE_IDS.contains(shape.getId())) {
                continue;
            }
            TreeMap<String, Node> traits = new TreeMap<>();
            shape.getTrait(EndpointTrait.class)
                    .ifPresent(t -> traits.put(EndpointTrait.ID.toString(), endpoint(t)));
            shape.getTrait(HttpApiKeyAuthTrait.class)
                    .ifPresent(t -> traits.put(HttpApiKeyAuthTrait.ID.toString(), httpApiKeyAuth(t)));
            shape.asServiceShape()
                    .flatMap(service -> service.getTrait(ServiceTrait.class)
                            .map(t -> awsService(service, t)))
                    .ifPresent(value -> traits.put(ServiceTrait.ID.toString(), value));
            if (!traits.isEmpty()) {
                ObjectNode.Builder builder = ObjectNode.builder();
                traits.forEach(builder::withMember);
                shapes.put(shape.getId().toString(), builder.build());
            }
        }
        ObjectNode.Builder builder = ObjectNode.builder();
        shapes.forEach(builder::withMember);
        return builder.build();
    }

    private static Node endpoint(EndpointTrait trait) {
        SmithyPattern hostPrefix = trait.getHostPrefix();
        return ObjectNode.builder()
                .withMember("hostPrefix", hostPrefix.toString())
                .withMember("segments", hostPrefix.getSegments().stream()
                        .map(segment -> ObjectNode.builder()
                                .withMember(segment.isLabel() ? "label" : "literal", segment.getContent())
                                .build())
                        .collect(ArrayNode.collect()))
                .build();
    }

    private static Node httpApiKeyAuth(HttpApiKeyAuthTrait trait) {
        return ObjectNode.builder()
                .withMember("name", trait.getName())
                .withMember("in", trait.getIn().toString())
                .withOptionalMember("scheme", trait.getScheme().map(Node::from))
                .build();
    }

    /** The resolved values, with the doc ID that {@code resolveDocId} derives. */
    private static Node awsService(ServiceShape service, ServiceTrait trait) {
        return ObjectNode.builder()
                .withMember("sdkId", trait.getSdkId())
                .withMember("arnNamespace", trait.getArnNamespace())
                .withMember("cloudFormationName", trait.getCloudFormationName())
                .withMember("cloudTrailEventSource", trait.getCloudTrailEventSource())
                .withMember("resolvedDocId", trait.resolveDocId(service))
                .withMember("endpointPrefix", trait.getEndpointPrefix())
                .withOptionalMember("cloudWatchNamespace", trait.getCloudWatchNamespace().map(Node::from))
                .build();
    }

    private static void regenerateIdl(Path root) throws Exception {
        Path idlExpected = root.resolve("expected").resolve("idl");
        Files.createDirectories(idlExpected);
        TreeMap<String, Node> idlOutcomes = new TreeMap<>();
        for (String group : List.of("valid", "danger", "unsupported", "invalid")) {
            List<Path> fixtures = new ArrayList<>();
            try (Stream<Path> files = Files.list(root.resolve("idl").resolve(group))) {
                files.filter(p -> Files.isDirectory(p) || p.toString().endsWith(".smithy"))
                        .sorted()
                        .forEach(fixtures::add);
            }
            for (Path fixture : fixtures) {
                String stem = fixture.getFileName().toString().replace(".smithy", "");
                ValidatedResult<Model> result = importSorted(Model.assembler(), fixture).assemble();
                TreeSet<String> errors = new TreeSet<>();
                TreeSet<String> dangers = new TreeSet<>();
                ValidationEvent first = null;
                for (ValidationEvent event : result.getValidationEvents()) {
                    if (event.getSeverity() == Severity.ERROR) {
                        errors.add(event.getId());
                        if (first == null) {
                            first = event;
                        }
                    } else if (event.getSeverity() == Severity.DANGER) {
                        dangers.add(event.getId());
                    }
                }
                boolean accepted = errors.isEmpty() && result.getResult().isPresent();
                ObjectNode.Builder outcome = ObjectNode.builder()
                        .withMember("accepted", accepted)
                        .withMember("errors", errors.stream().map(Node::from).collect(ArrayNode.collect()))
                        .withMember("dangers", dangers.stream().map(Node::from).collect(ArrayNode.collect()));
                if (first != null) {
                    String file = first.getSourceLocation().getFilename();
                    String fileName = file.isEmpty() ? "" : Path.of(file).getFileName().toString();
                    outcome.withMember("firstError", ObjectNode.builder()
                            .withMember("file", fileName)
                            .withMember("line", first.getSourceLocation().getLine())
                            .withMember("column", first.getSourceLocation().getColumn())
                            .withMember("message", first.getMessage())
                            .build());
                }
                idlOutcomes.put(group + "/" + stem, outcome.build());
                if (accepted) {
                    // `unwrap` also rejects DANGER events, which these fixtures may contain.
                    Model model = result.getResult().get();
                    // Shapes a fixture adds to the prelude namespace are kept; only the prelude's
                    // own shapes are left out.
                    ObjectNode serialized = ModelSerializer.builder()
                            .includePrelude(true)
                            .shapeFilter(shape -> !PRELUDE_IDS.contains(shape.getId().withoutMember()))
                            .build()
                            .serialize(model);
                    Files.writeString(idlExpected.resolve(stem + ".json"), Node.prettyPrintJson(serialized) + "\n");
                    Path mixinsFile = idlExpected.resolve(stem + ".mixins.json");
                    ObjectNode mixins = mixinResolution(model);
                    if (mixins.isEmpty()) {
                        Files.deleteIfExists(mixinsFile);
                    } else {
                        Files.writeString(mixinsFile, Node.prettyPrintJson(mixins) + "\n");
                    }
                }
            }
        }
        ObjectNode.Builder cases = ObjectNode.builder();
        idlOutcomes.forEach(cases::withMember);
        ObjectNode document = ObjectNode.builder()
                .withMember("generator", GENERATOR)
                .withMember("outcomes", cases.build())
                .build();
        Files.writeString(idlExpected.resolve("outcomes.json"), Node.prettyPrintJson(document) + "\n");
    }

    /**
     * How Java resolved the mixins of every shape that has them: the mixins, and for the shape and
     * each member, its effective traits and the IDs of its introduced (own) traits. Members, in
     * order, also list their name, target, and mixin members. Synthetic traits are left out.
     *
     * <p>The serialized model alone cannot check this, because it is in the declared form that
     * both implementations resolve when loading it.
     */
    private static ObjectNode mixinResolution(Model model) {
        ObjectNode.Builder shapes = ObjectNode.builder();
        model.shapes()
                .filter(shape -> !shape.isMemberShape() && !shape.getMixins().isEmpty())
                .sorted(Comparator.comparing(Shape::getId))
                .forEach(shape -> {
                    // An array, because member order is significant.
                    ArrayNode.Builder members = ArrayNode.builder();
                    for (MemberShape member : shape.members()) {
                        members.withValue(resolved(member)
                                .withMember("name", member.getMemberName())
                                .withMember("target", member.getTarget().toString())
                                .build());
                    }
                    shapes.withMember(shape.getId().toString(), resolved(shape)
                            .withMember("members", members.build())
                            .build());
                });
        return shapes.build();
    }

    private static ObjectNode.Builder resolved(Shape shape) {
        ObjectNode.Builder traits = ObjectNode.builder();
        shape.getAllTraits().values().stream()
                .filter(t -> !t.isSynthetic())
                .sorted(Comparator.comparing(Trait::toShapeId))
                .forEach(t -> traits.withMember(t.toShapeId().toString(), withoutLocations(t.toNode())));
        return ObjectNode.builder()
                .withMember("mixins", shape.getMixins().stream()
                        .map(id -> Node.from(id.toString()))
                        .collect(ArrayNode.collect()))
                .withMember("traits", traits.build())
                .withMember("introduced", shape.getIntroducedTraits().values().stream()
                        .filter(t -> !t.isSynthetic())
                        .map(t -> t.toShapeId().toString())
                        .sorted()
                        .map(Node::from)
                        .collect(ArrayNode.collect()));
    }

    private static void regenerateAssembly(Path root) throws Exception {
        Path expected = root.resolve("expected").resolve("assembly");
        Files.createDirectories(expected);
        TreeMap<String, Node> outcomes = new TreeMap<>();
        List<Path> cases = new ArrayList<>();
        try (Stream<Path> files = Files.list(root.resolve("assembly"))) {
            files.filter(Files::isDirectory).sorted().forEach(cases::add);
        }
        TraitFactory traitFactory = TraitFactory.createServiceFactory();
        for (Path dir : cases) {
            String name = dir.getFileName().toString();
            ObjectNode spec = Node.parse(Files.readString(dir.resolve("case.json"))).expectObjectNode();
            ObjectNode generate = spec.getObjectMember("serializeWithPrelude").orElse(null);
            if (generate != null) {
                // An input file generated from another one: the model serialized with its
                // prelude shapes, as the smithy-build `model` plugin writes it with
                // `includePreludeShapes`.
                Model source = Model.assembler()
                        .addImport(dir.resolve(generate.expectStringMember("from").getValue()))
                        .assemble()
                        .unwrap();
                ObjectNode serialized = ModelSerializer.builder().includePrelude(true).build().serialize(source);
                Files.writeString(dir.resolve(generate.expectStringMember("to").getValue()),
                        Node.prettyPrintJson(serialized) + "\n");
            }
            ModelAssembler assembler = Model.assembler();
            for (Node element : spec.expectArrayMember("steps").getElements()) {
                applyStep(assembler, dir, element.expectObjectNode(), traitFactory);
            }
            ValidatedResult<Model> result = assembler.assemble();
            TreeSet<String> errors = new TreeSet<>();
            for (ValidationEvent event : result.getValidationEvents()) {
                if (event.getSeverity() == Severity.ERROR || event.getSeverity() == Severity.DANGER) {
                    errors.add(event.getId());
                }
            }
            boolean accepted = errors.isEmpty() && result.getResult().isPresent();
            ObjectNode.Builder outcome = ObjectNode.builder()
                    .withMember("accepted", accepted)
                    .withMember("errors", errors.stream().map(Node::from).collect(ArrayNode.collect()));
            if (accepted) {
                Model model = result.getResult().get();
                ObjectNode.Builder locations = ObjectNode.builder();
                for (Node key : spec.getArrayMember("locations").map(ArrayNode::getElements)
                        .orElse(List.of())) {
                    String target = key.expectStringNode().getValue();
                    locations.withMember(target, sourceFile(model, target));
                }
                outcome.withMember("locations", locations.build());
                // Shapes a model adds to the prelude namespace are kept; only the prelude's own
                // shapes are left out.
                ObjectNode serialized = ModelSerializer.builder()
                        .includePrelude(true)
                        .shapeFilter(shape -> !PRELUDE_IDS.contains(shape.getId().withoutMember()))
                        .build()
                        .serialize(model);
                Files.writeString(expected.resolve(name + ".json"), Node.prettyPrintJson(serialized) + "\n");
            }
            outcomes.put(name, outcome.build());
        }
        ObjectNode.Builder caseNodes = ObjectNode.builder();
        outcomes.forEach(caseNodes::withMember);
        ObjectNode document = ObjectNode.builder()
                .withMember("generator", GENERATOR)
                .withMember("outcomes", caseNodes.build())
                .build();
        Files.writeString(expected.resolve("outcomes.json"), Node.prettyPrintJson(document) + "\n");
    }

    /** Applies one {@code case.json} step to {@code assembler}. Paths are relative to the case. */
    private static void applyStep(ModelAssembler assembler, Path dir, ObjectNode step, TraitFactory traitFactory) {
        if (step.getStringMember("addShapes").isPresent()) {
            // The shapes of a file, added one by one as if built in code.
            boolean disablePrelude = step.getBooleanMemberOrDefault("disablePrelude", false);
            ModelAssembler loader = Model.assembler();
            if (disablePrelude) {
                loader.disablePrelude();
            }
            Model source = loader.addImport(dir.resolve(step.expectStringMember("addShapes").getValue()))
                    .assemble().unwrap();
            for (Shape shape : source.toSet()) {
                if (!shape.isMemberShape() && (disablePrelude || !Prelude.isPreludeShape(shape))) {
                    assembler.addShape(shape);
                }
            }
        } else if (step.getStringMember("addModel").isPresent()) {
            Path file = dir.resolve(step.expectStringMember("addModel").getValue());
            assembler.addModel(Model.assembler().addImport(file).assemble().unwrap());
        } else if (step.getStringMember("addFile").isPresent()) {
            assembler.addImport(dir.resolve(step.expectStringMember("addFile").getValue()));
        } else if (step.getStringMember("putMetadata").isPresent()) {
            assembler.putMetadata(step.expectStringMember("putMetadata").getValue(),
                    withoutLocations(step.expectMember("value")));
        } else if (step.getStringMember("addTrait").isPresent()) {
            ShapeId target = ShapeId.from(step.expectStringMember("addTrait").getValue());
            ShapeId traitId = ShapeId.from(step.expectStringMember("trait").getValue());
            Node value = withoutLocations(step.expectMember("value"));
            Trait trait = traitFactory.createTrait(traitId, target, value)
                    .orElseGet(() -> new DynamicTrait(traitId, value));
            assembler.addTrait(target, trait);
        } else {
            throw new IllegalArgumentException("Unknown step in " + dir + ": " + Node.printJson(step));
        }
    }

    /**
     * A copy of {@code node} without source locations, like a value created in code. Values in
     * {@code case.json} carry the locations of that file, which would otherwise keep two equal
     * values created in code from being treated as created in code.
     */
    private static Node withoutLocations(Node node) {
        if (node.isArrayNode()) {
            return ArrayNode.fromNodes(node.expectArrayNode().getElements().stream()
                    .map(Regenerate::withoutLocations)
                    .collect(Collectors.toList()));
        } else if (node.isObjectNode()) {
            ObjectNode.Builder builder = ObjectNode.builder();
            node.expectObjectNode().getStringMap().forEach((k, v) -> builder.withMember(k, withoutLocations(v)));
            return builder.build();
        } else if (node.isStringNode()) {
            return Node.from(node.expectStringNode().getValue());
        } else if (node.isNumberNode()) {
            return Node.from(node.expectNumberNode().getValue());
        } else if (node.isBooleanNode()) {
            return Node.from(node.expectBooleanNode().getValue());
        }
        return Node.nullNode();
    }

    /**
     * The file name a shape, member, or trait ({@code SHAPE_ID@TRAIT_ID}) came from, or an empty
     * string for one created in code.
     */
    private static String sourceFile(Model model, String target) {
        String[] parts = target.split("@", 2);
        Shape shape = model.expectShape(ShapeId.from(parts[0]));
        SourceLocation location = parts.length == 1
                ? shape.getSourceLocation()
                : shape.findTrait(ShapeId.from(parts[1])).orElseThrow().getSourceLocation();
        if (location == SourceLocation.NONE || location.getFilename().isEmpty()
                || location.getFilename().equals("N/A")) {
            return "";
        }
        return Path.of(location.getFilename()).getFileName().toString();
    }

    /**
     * Imports a fixture file, or the files of a fixture directory in sorted order, matching
     * the order the Rust harness adds them. {@code addImport} on a directory follows the file
     * system's order, which decides the order of merged trait arrays.
     */
    private static ModelAssembler importSorted(ModelAssembler assembler, Path fixture) throws Exception {
        if (!Files.isDirectory(fixture)) {
            return assembler.addImport(fixture);
        }
        try (Stream<Path> files = Files.list(fixture)) {
            files.sorted().forEach(assembler::addImport);
        }
        return assembler;
    }

    private static ArrayNode ids(Collection<? extends Shape> shapes) {
        return shapes.stream().map(s -> Node.from(s.getId().toString())).collect(ArrayNode.collect());
    }

    private static ArrayNode sortedIds(Collection<? extends Shape> shapes) {
        return shapes.stream().map(s -> s.getId().toString()).sorted().map(Node::from).collect(ArrayNode.collect());
    }

    private static <T extends Shape> ObjectNode byId(Stream<T> shapes, Function<T, Node> value) {
        TreeMap<String, Node> entries = new TreeMap<>();
        shapes.forEach(shape -> entries.put(shape.getId().toString(), value.apply(shape)));
        ObjectNode.Builder builder = ObjectNode.builder();
        entries.forEach(builder::withMember);
        return builder.build();
    }

    private static Node knowledge(Model model) {
        TopDownIndex topDown = TopDownIndex.of(model);
        OperationIndex operations = OperationIndex.of(model);
        BottomUpIndex bottomUp = BottomUpIndex.of(model);
        Stream<EntityShape> entities = Stream.concat(
                model.getServiceShapes().stream(), model.getResourceShapes().stream());
        List<ServiceShape> services = model.getServiceShapes().stream()
                .sorted(Comparator.comparing(Shape::getId)).collect(Collectors.toList());

        ObjectNode topDownNode = byId(entities, entity -> ObjectNode.builder()
                .withMember("operations", ids(topDown.getContainedOperations(entity)))
                .withMember("resources", ids(topDown.getContainedResources(entity)))
                .build());

        ObjectNode operationsNode = byId(model.getOperationShapes().stream(), operation -> {
            ObjectNode.Builder errorsIn = ObjectNode.builder();
            for (ServiceShape service : services) {
                if (topDown.getContainedOperations(service).contains(operation)) {
                    errorsIn.withMember(service.getId().toString(), ids(operations.getErrors(service, operation)));
                }
            }
            return ObjectNode.builder()
                    .withMember("input", operations.expectInputShape(operation).getId().toString())
                    .withMember("output", operations.expectOutputShape(operation).getId().toString())
                    .withMember("meaningfulInput", operations.getInput(operation)
                            .<Node>map(s -> Node.from(s.getId().toString())).orElse(Node.nullNode()))
                    .withMember("meaningfulOutput", operations.getOutput(operation)
                            .<Node>map(s -> Node.from(s.getId().toString())).orElse(Node.nullNode()))
                    .withMember("inputMembers", ids(operations.getInputMembers(operation).values()))
                    .withMember("outputMembers", ids(operations.getOutputMembers(operation).values()))
                    .withMember("directErrors", ids(operations.getErrors(operation)))
                    .withMember("errorsIn", errorsIn.build())
                    .build();
        });

        ObjectNode structuresNode = byId(model.getStructureShapes().stream(), structure -> ObjectNode.builder()
                .withMember("inputBindings", sortedIds(operations.getInputBindings(structure)))
                .withMember("outputBindings", sortedIds(operations.getOutputBindings(structure)))
                .withMember("errorBindings", sortedIds(operations.getErrorBindings(structure)))
                .withMember("isInput", operations.isInputStructure(structure))
                .withMember("isOutput", operations.isOutputStructure(structure))
                .build());

        // Java records one parent path per entity even when several exist; Rust only compares
        // the paths it can prove are unique.
        ObjectNode.Builder bottomUpNode = ObjectNode.builder();
        for (ServiceShape service : services) {
            Stream<Shape> contained = Stream.concat(
                    topDown.getContainedOperations(service).stream(),
                    topDown.getContainedResources(service).stream());
            bottomUpNode.withMember(service.getId().toString(),
                    byId(contained, entity -> ids(bottomUp.getAllParents(service, entity))));
        }

        return ObjectNode.builder()
                .withMember("generator", GENERATOR)
                .withMember("topDown", topDownNode)
                .withMember("operations", operationsNode)
                .withMember("structures", structuresNode)
                .withMember("bottomUp", bottomUpNode.build())
                .build();
    }
}
