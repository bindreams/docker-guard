use serde_json::{Value, json};

use super::*;

/// `{type: object, additionalProperties: false, required: [Image], properties: {Image: {const: "x"}}}`
fn valid() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["Image"],
        "properties": {"Image": {"const": "x"}},
    })
}

fn with(mut schema: Value, keyword: &str, value: Value) -> Value {
    schema[keyword] = value;
    schema
}

fn without(mut schema: Value, keyword: &str) -> Value {
    schema.as_object_mut().expect("an object").remove(keyword);
    schema
}

#[track_caller]
fn compiled(schema: &Value) -> Schema {
    Schema::compile(schema).unwrap_or_else(|error| panic!("{schema}: {error}"))
}

#[track_caller]
fn refusal(schema: &Value) -> SchemaError {
    match Schema::compile(schema) {
        Ok(_) => panic!("{schema}: compiled"),
        Err(error) => error,
    }
}

/// The pointer a refusal of our own names.
#[track_caller]
fn place(error: &SchemaError) -> &str {
    assert!(
        !matches!(error, SchemaError::Validator(_)),
        "jsonschema's refusal: {error}"
    );
    error.at().as_str()
}

// Loading =====

#[skuld::test]
fn the_valid_schema_compiles() {
    compiled(&valid());
    compiled(&json!(true));
    compiled(&json!(false));
}

#[skuld::test]
fn unknown_keyword() {
    for keyword in ["additionalProperites", "format", "patternProperties", "$schema", "if"] {
        let error = refusal(&with(valid(), keyword, json!(false)));
        match &error {
            SchemaError::UnknownKeyword { keyword: named, .. } => assert_eq!(named, keyword),
            other => panic!("{keyword}: {other:?}"),
        }
        assert_eq!(place(&error), "", "{keyword}");
    }
    let error = refusal(&with(valid(), "x-match", json!("y")));
    assert!(matches!(error, SchemaError::NotBuilt { .. }), "{error:?}");
}

/// A refusal says why, and what to write instead.
#[track_caller]
fn assert_says_what_to_write(error: &SchemaError) {
    let message = error.to_string();
    let advice = "a policy lists what it allows, so use `anyOf`, `enum` or `properties`";
    assert!(message.contains(advice), "{message}");
}

#[skuld::test]
fn not_is_not_supported() {
    let schema = with(valid(), "not", json!({"required": ["Privileged"]}));
    let error = refusal(&schema);
    assert!(matches!(error, SchemaError::Not { .. }), "{schema}: {error:?}");
    assert_eq!(place(&error), "", "{schema}");
    assert_says_what_to_write(&error);
}

#[skuld::test]
fn one_of_is_not_supported() {
    let schema = with(valid(), "oneOf", json!([true]));
    let error = refusal(&schema);
    assert!(matches!(error, SchemaError::OneOf { .. }), "{schema}: {error:?}");
    assert_eq!(place(&error), "", "{schema}");
    assert_says_what_to_write(&error);
}

#[skuld::test]
fn the_pointer_escapes_names() {
    let schema = json!({"type": "object", "additionalProperties": true, "properties": {"a/b~c": {"nope": 1}}});
    assert_eq!(place(&refusal(&schema)), "/properties/a~1b~0c");
}

#[skuld::test]
fn open_object_by_omission() {
    for schema in [
        without(valid(), "additionalProperties"),
        without(without(valid(), "additionalProperties"), "properties"),
        json!({"const": {"a": 1}, "properties": {"a": true}}),
        json!({"enum": [{"a": 1}], "required": ["a"]}),
    ] {
        let error = refusal(&schema);
        assert!(matches!(error, SchemaError::OpenObject { .. }), "{schema}: {error:?}");
    }
    compiled(&with(valid(), "additionalProperties", json!(true)));
}

#[skuld::test]
fn unanchored_pattern() {
    let places = |pattern: &str| {
        let mut under_property = valid();
        under_property["properties"]["Image"] = json!({"type": "string", "pattern": pattern});
        let under_names = with(valid(), "propertyNames", json!({"type": "string", "pattern": pattern}));
        [under_property, under_names]
    };
    for pattern in ["foo", "^foo", "foo$", "^a|b$", "(?m)^foo$", ""] {
        for schema in places(pattern) {
            let error = refusal(&schema);
            assert!(
                matches!(error, SchemaError::UnanchoredPattern { .. }),
                "{schema}: {error:?}"
            );
        }
    }
    for pattern in ["^foo$", "^(a|b)$", "^.*foo.*$"] {
        for schema in places(pattern) {
            compiled(&schema);
        }
    }
}

#[skuld::test]
fn unsupported_regex() {
    for pattern in ["^(?=a)a$", r"^(a)\1$"] {
        let error = refusal(&json!({"type": "string", "pattern": pattern}));
        assert!(
            matches!(error, SchemaError::UnsupportedPattern { .. }),
            "{pattern}: {error:?}"
        );
    }
}

#[skuld::test]
fn open_array_by_omission() {
    let listed = json!({"type": "array", "prefixItems": [{"const": "a"}]});
    for schema in [listed.clone(), json!({"const": ["a"], "prefixItems": [true]})] {
        let error = refusal(&schema);
        assert!(matches!(error, SchemaError::OpenArray { .. }), "{schema}: {error:?}");
    }
    let counted = with(listed, "minItems", json!(0));
    compiled(&with(counted.clone(), "items", json!(false)));
    compiled(&with(counted, "items", json!({"type": "string"})));
}

#[skuld::test]
fn listed_items_without_min_items() {
    let listed = json!({"type": "array", "prefixItems": [{"const": "a"}], "items": false});
    for schema in [
        listed.clone(),
        json!({"const": ["a"], "prefixItems": [true], "items": true}),
    ] {
        let error = refusal(&schema);
        assert!(
            matches!(error, SchemaError::OptionalPrefix { .. }),
            "{schema}: {error:?}"
        );
        assert_eq!(place(&error), "", "{schema}");
    }
    // The number that asks for all of them: 1 would leave the second out.
    let two = refusal(&json!({"type": "array", "prefixItems": [true, true], "items": false})).to_string();
    assert!(two.contains("`minItems: 2`"), "{two}");
    assert_passes(&with(listed.clone(), "minItems", json!(0)), &json!([]));
    assert_schema_miss(&with(listed, "minItems", json!(1)), &json!([]));
}

/// The kind a refusal of `schema` says `keyword` restricts.
#[track_caller]
fn assert_untyped(schema: &Value, keyword: &str, kind: &str) {
    match refusal(schema) {
        SchemaError::UntypedKeyword {
            keyword: named,
            kind: of,
            ..
        } => assert_eq!((named, of), (keyword, kind), "{schema}"),
        other => panic!("{schema}: {other:?}"),
    }
}

#[skuld::test]
fn kind_keyword_without_its_type() {
    let object = json!({"type": "object", "additionalProperties": true});
    let array = json!({"type": "array", "items": true});
    let string = json!({"type": "string"});
    let number = json!({"type": "number"});
    for (keyword, value, kind, typed) in [
        ("properties", json!({"a": true}), "object", &object),
        ("required", json!(["a"]), "object", &object),
        ("additionalProperties", json!(false), "object", &object),
        ("propertyNames", json!(false), "object", &object),
        ("items", json!({"enum": ["/app"]}), "array", &array),
        ("prefixItems", json!([true]), "array", &array),
        ("minItems", json!(1), "array", &array),
        ("maxItems", json!(1), "array", &array),
        ("uniqueItems", json!(true), "array", &array),
        ("minLength", json!(1), "string", &string),
        ("maxLength", json!(1), "string", &string),
        ("pattern", json!("^a$"), "string", &string),
        ("minimum", json!(0), "number", &number),
        ("maximum", json!(1024), "number", &number),
    ] {
        // No `type`, or one under which the keyword never applies.
        let other = if kind == "string" { &number } else { &string };
        for schema in [json!({}), other.clone()] {
            assert_untyped(&with(schema, keyword, value.clone()), keyword, kind);
        }
        let mut schema = with(typed.clone(), keyword, value);
        if keyword == "prefixItems" {
            schema["minItems"] = json!(0);
        }
        compiled(&schema);
    }
    compiled(&json!({"const": "a", "minLength": 1}));
    compiled(&json!({"enum": ["a"], "pattern": "^a$"}));
}

#[skuld::test]
fn a_type_includes_every_restricted_kind() {
    compiled(&json!({"type": ["array", "string"], "items": true, "maxLength": 1}));
    compiled(&json!({"type": "integer", "maximum": 1}));
    compiled(&json!({"type": ["null", "integer"], "minimum": 1}));
    assert_untyped(
        &json!({"type": "string", "maxLength": 1, "maximum": 1024}),
        "maximum",
        "number",
    );
    assert_untyped(&json!({"type": ["null", "string"], "items": true}), "items", "array");
}

/// A `$ref` can apply the schema under `propertyNames` to any value, so it states its `type` like any other.
#[skuld::test]
fn a_key_schema_states_its_type() {
    let object = json!({"type": "object", "additionalProperties": true});
    let applied_to_a_value = with(
        with(object.clone(), "propertyNames", json!({"pattern": "^a$"})),
        "properties",
        json!({"v": {"$ref": "#/propertyNames"}}),
    );
    for (schema, pointer) in [
        (applied_to_a_value, "/propertyNames"),
        (
            with(object.clone(), "propertyNames", json!({"pattern": "^a$"})),
            "/propertyNames",
        ),
        (
            with(object.clone(), "propertyNames", json!({"maximum": 3})),
            "/propertyNames",
        ),
        (
            with(object.clone(), "propertyNames", json!({"type": "string", "maximum": 3})),
            "/propertyNames",
        ),
        (
            with(
                object.clone(),
                "propertyNames",
                json!({"type": "string", "anyOf": [{"pattern": "^a$"}]}),
            ),
            "/propertyNames/anyOf/0",
        ),
    ] {
        let error = refusal(&schema);
        assert!(
            matches!(error, SchemaError::UntypedKeyword { .. }),
            "{schema}: {error:?}"
        );
        assert_eq!(place(&error), pointer, "{schema}");
    }
    compiled(&with(
        object,
        "propertyNames",
        json!({"type": "string", "pattern": "^a$"}),
    ));
}

#[skuld::test]
fn typed_object_or_array_left_open() {
    for kinds in [json!("object"), json!(["null", "object"])] {
        let schema = json!({"type": kinds});
        let error = refusal(&schema);
        assert!(matches!(error, SchemaError::OpenObject { .. }), "{schema}: {error:?}");
        compiled(&with(schema, "additionalProperties", json!(true)));
    }
    for kinds in [json!("array"), json!(["string", "array"])] {
        let schema = json!({"type": kinds});
        let error = refusal(&schema);
        assert!(matches!(error, SchemaError::OpenArray { .. }), "{schema}: {error:?}");
        compiled(&with(schema, "items", json!(true)));
    }
    // The values are written out.
    compiled(&json!({"type": "object", "const": {"a": 1}}));
    compiled(&json!({"type": "object", "enum": [{}]}));
    compiled(&json!({"type": "array", "const": [1]}));
    compiled(&json!({"type": "array", "enum": [[]]}));
    // Anything.
    compiled(&json!(true));
}

#[skuld::test]
fn a_schema_says_which_values_it_admits() {
    for (schema, pointer) in [
        (json!({}), ""),
        (json!({"title": "t", "description": "d", "$comment": "c"}), ""),
        (json!({"$defs": {"a": true}}), ""),
        (
            json!({"type": "object", "additionalProperties": false, "properties": {"HostConfig": {}}}),
            "/properties/HostConfig",
        ),
    ] {
        let error = refusal(&schema);
        assert!(matches!(error, SchemaError::ValuesUnsaid { .. }), "{schema}: {error:?}");
        assert_eq!(place(&error), pointer, "{schema}");
        assert!(error.to_string().contains("write `true` for anything"), "{error}");
    }
    // Each of these is enough.
    for schema in [
        json!({"type": "null"}),
        json!({"const": 1}),
        json!({"enum": [1]}),
        json!({"$ref": "#/$defs/d", "$defs": {"d": true}}),
        json!({"allOf": [true]}),
        json!({"anyOf": [true]}),
    ] {
        compiled(&schema);
    }
}

#[skuld::test]
fn unused_definition() {
    let object = json!({"type": "object", "additionalProperties": true});
    let string = json!({"type": "string"});
    let with_defs = |definitions| with(object.clone(), "$defs", definitions);
    for (schema, pointer) in [
        (with_defs(json!({"create": string})), "/$defs/create"),
        // A `$ref` to the whole schema does not point into the definition.
        (
            json!({"type": "array", "items": {"$ref": "#"}, "$defs": {"a": string}}),
            "/$defs/a",
        ),
        // A `$ref` from inside the definition is no use of it.
        (
            with_defs(json!({"a": {"type": "array", "items": {"$ref": "#/$defs/a"}}})),
            "/$defs/a",
        ),
        // Nor is one from a definition that is unused itself.
        (
            with_defs(json!({"a": {"type": "array", "items": {"$ref": "#/$defs/b"}}, "b": string})),
            "/$defs/a",
        ),
        // The one to blame is the one nothing points to, wherever it stands.
        (
            with_defs(json!({"a": string, "b": {"type": "array", "items": {"$ref": "#/$defs/a"}}})),
            "/$defs/b",
        ),
        (
            with_defs(json!({
                "a": {"type": "array", "items": {"$ref": "#/$defs/b"}},
                "b": {"type": "array", "items": {"$ref": "#/$defs/a"}},
            })),
            "/$defs/a",
        ),
        // A definition inside a used one.
        (
            json!({"$ref": "#/$defs/a", "$defs": {"a": {"type": "string", "$defs": {"b": string}}}}),
            "/$defs/a/$defs/b",
        ),
        // A `$ref` into a definition applies only the part it points to.
        (
            json!({
                "$ref": "#/$defs/a/properties/x",
                "$defs": {"a": {"type": "object", "additionalProperties": true, "properties": {"x": string}}},
            }),
            "/$defs/a",
        ),
        (
            json!({
                "$ref": "#/$defs/a/$defs/b",
                "$defs": {"a": {"$ref": "#/$defs/c", "$defs": {"b": string}}, "c": object},
            }),
            "/$defs/a",
        ),
        // `ab` is not inside `a`: neither what points to `ab` nor what `ab` holds counts for `a`.
        (
            json!({"$ref": "#/$defs/ab", "$defs": {"a": string, "ab": {"$ref": "#/$defs/c"}, "c": string}}),
            "/$defs/a",
        ),
    ] {
        let error = refusal(&schema);
        assert!(matches!(error, SchemaError::UnusedDef { .. }), "{schema}: {error:?}");
        assert_eq!(place(&error), pointer, "{schema}");
    }
    for schema in [
        // Each is used by the one after it.
        json!({"$ref": "#/$defs/c", "$defs": {"a": string, "b": {"$ref": "#/$defs/a"}, "c": {"$ref": "#/$defs/b"}}}),
        json!({"$ref": "#/%24defs/a", "$defs": {"a": string}}),
        with_defs(json!({})),
        // A property of this name holds no definitions.
        with(object.clone(), "properties", json!({"$defs": {"type": "string"}})),
    ] {
        compiled(&schema);
    }
}

#[skuld::test]
fn two_declared_spellings_do_not_load() {
    let object = json!({"type": "object", "additionalProperties": true});
    for (schema, pointer, spellings) in [
        (
            with(object.clone(), "properties", json!({"Name": true, "name": true})),
            "",
            ["Name", "name"],
        ),
        // Wherever in the schema the two are.
        (
            with(
                with(object.clone(), "properties", json!({"type": true})),
                "$defs",
                json!({"d": with(object.clone(), "required", json!(["Type"]))}),
            ),
            "",
            ["Type", "type"],
        ),
        // Spellings as Go's decoder matches them.
        (
            with(
                object.clone(),
                "properties",
                json!({"a": with(object.clone(), "required", json!(["Sysctls", "\u{17f}ysctls"]))}),
            ),
            "/properties/a",
            ["Sysctls", "\u{17f}ysctls"],
        ),
    ] {
        let error = refusal(&schema);
        match &error {
            SchemaError::TwoSpellings { first, second, .. } => assert_eq!([first, second], spellings, "{schema}"),
            other => panic!("{schema}: {other:?}"),
        }
        assert_eq!(place(&error), pointer, "{schema}");
    }
    // One spelling, written more than once, is one name.
    let mut twice = with(object.clone(), "properties", json!({"Name": true}));
    twice["required"] = json!(["Name"]);
    twice["anyOf"] = json!([with(object, "required", json!(["Name"]))]);
    compiled(&twice);
}

#[skuld::test]
fn remote_ref() {
    for reference in ["https://example.com/s", "other.json#/a"] {
        let error = refusal(&json!({"$ref": reference}));
        assert!(matches!(error, SchemaError::Ref { .. }), "{reference}: {error:?}");
    }
    compiled(&json!({"$defs": {"a": {"type": "string"}}, "$ref": "#/$defs/a"}));
}

/// `jsonschema` takes whatever a `$ref` points at for a schema, also a place that was not read as one.
#[skuld::test]
fn ref_to_a_place_that_is_not_a_schema() {
    let document = json!({
        "type": "object",
        "additionalProperties": true,
        "properties": {
            "a": {"const": {"properties": {}, "nope": 1}, "enum": [{"nope": 1}]},
            "a%2Fconst": true,
            "u": {"$ref": "#/$defs/d"},
        },
        "$defs": {"d": true},
    });
    for reference in [
        "#/properties",
        "#/$defs",
        "#/properties/a/const",
        "#/properties/a/enum/0",
        // Read with percent escapes decoded, so this is `/properties/a/const`, not the property `a%2Fconst`.
        "#/properties/a%2Fconst",
    ] {
        let error = refusal(&with(document.clone(), "$ref", json!(reference)));
        assert!(matches!(error, SchemaError::Ref { .. }), "{reference}: {error:?}");
    }
    for reference in [
        "#",
        "#/properties/a",
        "#/$defs/d",
        "#/%24defs/d",
        "#/properties/a%252Fconst",
    ] {
        let mut nested = document.clone();
        nested["properties"]["r"] = json!({"$ref": reference});
        compiled(&nested);
    }
}

#[skuld::test]
fn ref_cycle_on_one_value() {
    let string = json!({"type": "string"});
    for (schema, pointer) in [
        (json!({"$ref": "#"}), ""),
        (
            json!({"$defs": {"a": {"$ref": "#/$defs/a"}}, "$ref": "#/$defs/a"}),
            "/$defs/a",
        ),
        // Also when nothing refers to the definition.
        (
            json!({"type": "string", "$defs": {"a": {"$ref": "#/$defs/a"}}}),
            "/$defs/a",
        ),
        (json!({"anyOf": [{"$ref": "#"}, string]}), "/anyOf/0"),
        (json!({"allOf": [string, {"$ref": "#"}]}), "/allOf/1"),
        (json!({"anyOf": [{"allOf": [{"$ref": "#"}]}]}), "/anyOf/0/allOf/0"),
        (
            json!({"type": "string", "$defs": {"a": {"$ref": "#/$defs/b"}, "b": {"$ref": "#/%24defs/a"}}}),
            "/$defs/a",
        ),
    ] {
        let error = refusal(&schema);
        assert!(matches!(error, SchemaError::RefCycle { .. }), "{schema}: {error:?}");
        assert_eq!(place(&error), pointer, "{schema}");
    }
}

#[skuld::test]
fn ref_recursion_into_the_document() {
    for schema in [
        json!({"type": "object", "additionalProperties": false, "properties": {"a": {"$ref": "#"}}}),
        json!({"type": "object", "additionalProperties": {"anyOf": [{"$ref": "#"}]}}),
        json!({"type": "array", "items": {"$ref": "#"}}),
        json!({"type": "array", "prefixItems": [{"$ref": "#"}], "items": false, "minItems": 0}),
        json!({"type": "object", "additionalProperties": true, "propertyNames": {"$ref": "#"}}),
        // Two ways to one schema are no cycle.
        json!({"$defs": {"a": true}, "allOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/a"}]}),
    ] {
        compiled(&schema);
    }
}

#[skuld::test]
fn const_is_data() {
    compiled(&json!({"const": {"format": 1, "properties": {}}}));
    compiled(&json!({"enum": [{"format": 1, "properties": {}}]}));
}

#[skuld::test]
fn not_a_schema() {
    for schema in [
        json!({"type": "object", "additionalProperties": true, "properties": {"a": 3}}),
        json!({"type": "array", "items": [true]}),
    ] {
        let error = refusal(&schema);
        assert!(matches!(error, SchemaError::NotASchema { .. }), "{schema}: {error:?}");
    }
    let error = refusal(&json!(3));
    assert!(matches!(error, SchemaError::NotASchema { .. }), "{error:?}");
}

#[skuld::test]
fn every_position_is_walked() {
    type Place = fn(Value) -> Value;
    let positions: [(&str, Place); 9] = [
        ("", |s| s),
        (
            "/properties/p",
            |s| json!({"type": "object", "additionalProperties": true, "properties": {"p": s}}),
        ),
        ("/$defs/d", |s| json!({"$ref": "#/$defs/d", "$defs": {"d": s}})),
        (
            "/additionalProperties",
            |s| json!({"type": "object", "additionalProperties": s}),
        ),
        (
            "/propertyNames",
            |s| json!({"type": "object", "additionalProperties": true, "propertyNames": s}),
        ),
        ("/items", |s| json!({"type": "array", "items": s})),
        (
            "/prefixItems/0",
            |s| json!({"type": "array", "prefixItems": [s], "items": false, "minItems": 0}),
        ),
        ("/allOf/0", |s| json!({"allOf": [s]})),
        ("/anyOf/0", |s| json!({"anyOf": [s]})),
    ];
    let faults = [
        json!({"nope": 1}),
        json!({}),
        json!({"type": "array", "items": true, "prefixItems": [true]}),
        json!({"type": "object", "properties": {"a": true}}),
        json!({"type": "array", "prefixItems": [true]}),
        json!({"type": "object"}),
        json!({"type": "array"}),
        json!({"$ref": "https://example.com/s"}),
        json!({"type": "string", "pattern": "a"}),
    ];
    for (pointer, position) in positions {
        compiled(&position(json!(true)));
        for fault in &faults {
            let schema = position(fault.clone());
            assert_eq!(place(&refusal(&schema)), pointer, "{schema}");
        }
    }
}

#[skuld::test]
fn every_supported_keyword_compiles() {
    compiled(&json!({
        "title": "t",
        "description": "d",
        "$comment": "c",
        "type": "object",
        "required": ["a"],
        "additionalProperties": false,
        "propertyNames": {"type": "string", "minLength": 1, "maxLength": 8, "pattern": "^[a-z]+$"},
        "properties": {
            "a": {"const": 1},
            "b": {"enum": [1, 2]},
            "c": {
                "type": "array",
                "prefixItems": [{"type": "integer", "minimum": 0, "maximum": 9}],
                "items": {"$ref": "#/$defs/s"},
                "minItems": 1,
                "maxItems": 3,
                "uniqueItems": true,
            },
            "d": {"allOf": [true], "anyOf": [true]},
        },
        "$defs": {"s": {"type": "string"}},
    }));
}

#[skuld::test]
fn validator_errors() {
    for schema in [
        json!({"$ref": "#/$defs/missing"}),
        json!({"$ref": "#name"}),
        json!({"type": 5}),
        json!({"type": "string", "minLength": -1}),
        // A keyword with a value of the wrong kind is `jsonschema`'s to refuse.
        json!({"$ref": 5}),
        json!({"type": "string", "pattern": 5}),
        json!({"allOf": {}}),
        json!({"type": "string", "$defs": 5}),
        with(valid(), "required", json!("Image")),
        with(valid(), "properties", json!(5)),
    ] {
        let error = refusal(&schema);
        assert!(matches!(error, SchemaError::Validator(_)), "{schema}: {error:?}");
    }
}

#[skuld::test]
fn schemas_are_equal_when_their_documents_are() {
    assert_eq!(compiled(&valid()), compiled(&valid()));
    assert_ne!(compiled(&valid()), compiled(&with(valid(), "title", json!("t"))));
}

// Checking a document =====

#[track_caller]
fn assert_passes(schema: &Value, document: &Value) {
    if let Err(miss) = compiled(schema).check(document) {
        panic!("{schema} {document}: {miss}");
    }
}

/// The places a schema miss names: in the document, and in the schema.
#[track_caller]
fn assert_schema_miss(schema: &Value, document: &Value) -> (String, String) {
    match compiled(schema).check(document) {
        Err(DocumentMiss::Schema { document, schema }) => (document.to_string(), schema.to_string()),
        other => panic!("{schema} {document}: expected Schema, got {other:?}"),
    }
}

#[track_caller]
fn assert_case_variant(schema: &Value, document: &Value, key: &str, declared: &str) {
    match compiled(schema).check(document) {
        Err(DocumentMiss::CaseVariant { key: k, declared: d }) => {
            assert_eq!((&*k, &*d), (key, declared), "{schema} {document}")
        }
        other => panic!("{schema} {document}: expected CaseVariant, got {other:?}"),
    }
}

#[skuld::test]
fn schema_miss() {
    let places = |document, schema: &str| (String::from(document), schema.to_owned());
    assert_eq!(assert_schema_miss(&valid(), &json!({})), places("", "/required"));
    assert_eq!(
        assert_schema_miss(&valid(), &json!({"Image": "y"})),
        places("/Image", "/properties/Image/const")
    );
    assert_passes(&valid(), &json!({"Image": "x"}));
}

#[skuld::test]
fn case_variant() {
    let open = with(valid(), "additionalProperties", json!(true));
    let document = json!({"Image": "x", "privileged": true});
    assert_passes(&open, &document);

    // Declared anywhere in the schema, looked for anywhere in the document.
    let mut declares = with(
        open,
        "$defs",
        json!({"d": {
            "type": "object",
            "additionalProperties": true,
            "properties": {"Privileged": false, "Sysctls": true},
        }}),
    );
    declares["properties"]["Nested"] = json!({"$ref": "#/$defs/d"});
    assert_case_variant(&declares, &document, "privileged", "Privileged");
    assert_case_variant(
        &declares,
        &json!({"Image": "x", "a": [{"b": {"PRIVILEGED": true}}]}),
        "PRIVILEGED",
        "Privileged",
    );
    assert_case_variant(
        &declares,
        &json!({"Image": "x", "\u{17f}ysctls": {}}),
        "\u{17f}ysctls",
        "Sysctls",
    );
    assert_case_variant(&declares, &json!({"image": "x"}), "image", "Image");
}

/// A name under `required` is declared too: in an open object, another spelling beside it would pass, and Go reads
/// both as one field.
#[skuld::test]
fn case_variant_of_a_required_name() {
    let schema = json!({"type": "object", "additionalProperties": true, "required": ["Privileged"]});
    let both = json!({"Privileged": false, "privileged": true});
    assert_case_variant(&schema, &both, "privileged", "Privileged");
    assert_passes(&schema, &json!({"Privileged": false}));
}

#[skuld::test]
fn declared_spelling_passes() {
    let mut schema = with(valid(), "additionalProperties", json!(true));
    schema["properties"]["Privileged"] = json!({"const": false});
    assert_passes(&schema, &json!({"Image": "x", "Privileged": false}));
}

#[skuld::test]
fn a_miss_shows_no_value() {
    let schema = compiled(&json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {"Env": {"type": "array", "items": {"type": "string", "pattern": "^A=.*$"}}},
    }));
    for (document, place) in [
        (json!({"Env": ["SECRET=hunter2"]}), "/properties/Env/items/pattern"),
        (json!({"Env": "hunter2"}), "/properties/Env/type"),
        (json!({"Cmd": "hunter2"}), "/additionalProperties"),
        (json!("hunter2"), "/type"),
    ] {
        let miss = schema.check(&document).expect_err("a miss");
        assert_eq!(miss.to_string(), format!("does not satisfy the schema at `#{place}`"));
        let debugged = format!("{miss:?}");
        assert!(!debugged.contains("hunter2"), "{debugged}");
        assert!(std::error::Error::source(&miss).is_none());
    }
}

/// Unicode digits are the `regex` crate's reading of `\d`; ECMA 262 means `0` to `9`.
#[skuld::test]
fn pattern_uses_the_regex_crate() {
    let schema = json!({"type": "string", "pattern": r"^\d+$"});
    assert_passes(&schema, &json!("\u{663}"));
    assert_schema_miss(&schema, &json!("a"));
}

#[skuld::test]
fn large_integers_are_compared_exactly() {
    let max = json!(18446744073709551615_u64);
    let below = json!(18446744073709551614_u64);
    for schema in [
        json!({"const": max}),
        json!({"enum": [max]}),
        json!({"type": "integer", "minimum": max}),
    ] {
        assert_passes(&schema, &max);
        assert_schema_miss(&schema, &below);
    }
    assert_schema_miss(&json!({"const": {"n": max}}), &json!({"n": below}));

    // 2^53 and the integer after it are one 64-bit float.
    let exact = json!(9007199254740992_u64);
    let after = json!(9007199254740993_u64);
    for schema in [
        json!({"type": "integer", "maximum": exact}),
        json!({"const": exact}),
        json!({"type": "number", "maximum": 9007199254740992.0}),
    ] {
        assert_passes(&schema, &exact);
        assert_schema_miss(&schema, &after);
    }
    assert_passes(
        &json!({"type": "array", "items": true, "uniqueItems": true}),
        &json!([exact, after]),
    );
}
