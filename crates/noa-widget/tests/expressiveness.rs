use noa_widget::{Manifest, WidgetError, content_digest, schema_document};
use serde_json::{Value, json};

fn binding(pointer: &str) -> Value {
    json!({"source":"data","pointer":pointer})
}

fn document(view: Value) -> Value {
    json!({
        "apiVersion":"noa.widget/v1", "id":"overview", "version":"1.0.0",
        "title":"Overview", "description":"A complete repository snapshot",
        "dataSchema":{
            "type":"object", "additionalProperties":false,
            "required":["message","tone","visible","disabled","value","rows"],
            "properties":{
                "message":{"type":"string","maxLength":65536},
                "tone":{"type":"string","enum":["default","muted","success","warning","error"]},
                "visible":{"type":"boolean"}, "disabled":{"type":"boolean"},
                "value":{"type":"number","minimum":0,"maximum":1},
                "rows":{"type":"array","maxItems":1000,"items":{
                    "type":"object","additionalProperties":false,"required":["id","name"],
                    "properties":{"id":{"type":"string"},"name":{"type":"string"}}
                }}
            }
        },
        "initialData":{"message":"Ready","tone":"success","visible":true,
            "disabled":false,"value":0.5,"rows":[]},
        "view":view,
        "actions":[{"id":"refresh","kind":"agent-event","payloadSchema":{
            "type":"object","properties":{},"additionalProperties":false
        }}]
    })
}

fn parse(value: &Value) -> Result<Manifest, WidgetError> {
    Manifest::from_slice(&serde_json::to_vec(value).unwrap())
}

fn table() -> Value {
    json!({"type":"table","id":"results","rows":binding("/rows"),"rowKey":"/id",
        "columns":[{"title":"Name","pointer":"/name"}]})
}

fn list() -> Value {
    json!({"type":"list","id":"items","items":binding("/rows"),"itemKey":"/id",
        "textPointer":"/name"})
}

#[test]
fn cards_and_semantic_styles_accept_complete_state_updates() {
    let value = document(json!({
        "type":"card","id":"root","title":binding("/message"),"subtitle":"Repository status",
        "padding":"lg","gap":"sm","tone":binding("/tone"),"visible":binding("/visible"),
        "children":[
            {"type":"text","id":"heading","text":"Checks","variant":"heading"},
            {"type":"row","id":"metrics","minItemWidth":240,"align":"stretch","children":[
                {"type":"metric","id":"metric","label":"Completion","value":binding("/value"),
                    "description":binding("/message"),"tone":binding("/tone")},
                {"type":"progress","id":"progress","value":binding("/value"),"tone":binding("/tone")}
            ]},
            {"type":"badge","id":"badge","text":binding("/message"),"tone":binding("/tone")},
            {"type":"divider","id":"divider"},
            {"type":"button","id":"refresh","label":"Refresh","action":"refresh",
                "variant":"primary","disabled":binding("/disabled")}
        ]
    }));
    let manifest = parse(&value).unwrap();
    for tone in ["default", "muted", "success", "warning", "error"] {
        let mut data = manifest.initial_data.clone();
        data["tone"] = json!(tone);
        data["disabled"] = json!(true);
        data["visible"] = json!(false);
        manifest.validate_data(&data).unwrap();
    }
    let minimal = document(json!({"type":"card","id":"card","children":[]}));
    parse(&minimal).unwrap();
    let mut missing = minimal;
    missing["view"].as_object_mut().unwrap().remove("children");
    assert!(parse(&missing).is_err());
}

#[test]
fn existing_packages_round_trip_without_new_defaults_or_digest_changes() {
    for bytes in [
        include_bytes!("../../../.noa-widgets/test-summary/widget.json").as_slice(),
        include_bytes!("../../../.noa-widgets/agent-request/widget.json").as_slice(),
        include_bytes!("../../../.noa-widgets/image-gallery/widget.json").as_slice(),
    ] {
        let mut original: Value = serde_json::from_slice(bytes).unwrap();
        // The original v1 contract already canonicalizes omitted actions to [].
        original
            .as_object_mut()
            .unwrap()
            .entry("actions")
            .or_insert_with(|| json!([]));
        let manifest = Manifest::from_slice(bytes).unwrap();
        let serialized = serde_json::to_value(&manifest).unwrap();
        assert_eq!(serialized, original);
        assert_eq!(
            content_digest(&serde_json::to_vec(&original).unwrap()),
            manifest.digest()
        );
    }
}

#[test]
fn repository_overview_validates_normal_running_failure_and_empty_fixtures() {
    let manifest = Manifest::from_slice(include_bytes!(
        "../../../.noa-widgets/repository-overview/widget.json"
    ))
    .unwrap();
    for fixture in [
        include_bytes!("../../../.noa-widgets/repository-overview/fixtures/normal.json").as_slice(),
        include_bytes!("../../../.noa-widgets/repository-overview/fixtures/running.json")
            .as_slice(),
        include_bytes!("../../../.noa-widgets/repository-overview/fixtures/failure.json")
            .as_slice(),
        include_bytes!("../../../.noa-widgets/repository-overview/fixtures/empty.json").as_slice(),
    ] {
        manifest
            .validate_data(&serde_json::from_slice(fixture).unwrap())
            .unwrap();
    }
}

#[test]
fn tones_require_a_bounded_string_enum_for_each_supported_component() {
    for node in [
        json!({"type":"text","id":"text","text":"Status"}),
        json!({"type":"badge","id":"badge","text":"Status"}),
        json!({"type":"metric","id":"metric","label":"Status","value":1}),
        json!({"type":"progress","id":"progress","value":0.5}),
        json!({"type":"card","id":"card","children":[]}),
    ] {
        let mut node = node;
        node["tone"] = binding("/tone");
        let value = document(node);
        let manifest = parse(&value).unwrap();
        let mut invalid = manifest.initial_data.clone();
        invalid["tone"] = json!("custom-color");
        assert!(manifest.validate_data(&invalid).is_err());

        for schema in [
            json!({"type":"string"}),
            json!({"type":"string","enum":["success","custom-color"]}),
            json!({"type":"boolean","enum":[true,false]}),
        ] {
            let mut invalid = value.clone();
            invalid["dataSchema"]["properties"]["tone"] = schema;
            assert!(parse(&invalid).is_err(), "{}", invalid["view"]["type"]);
        }
        let mut invalid = value;
        invalid["view"]["tone"] = json!("custom-color");
        assert!(parse(&invalid).is_err());
    }
}

#[test]
fn conditions_are_boolean_and_bind_to_declared_schema_locations() {
    for (node, key) in [
        (json!({"type":"divider","id":"line"}), "visible"),
        (
            json!({"type":"button","id":"refresh","label":"Refresh","action":"refresh"}),
            "disabled",
        ),
    ] {
        for bad in [
            json!("true"),
            json!(0),
            Value::Null,
            binding("/message"),
            binding("/missing"),
        ] {
            let mut invalid = node.clone();
            invalid[key] = bad;
            assert!(parse(&document(invalid)).is_err(), "{key}");
        }
        let mut node = node;
        node[key] = binding(&format!("/{key}"));
        let manifest = parse(&document(node)).unwrap();
        let mut invalid = manifest.initial_data.clone();
        invalid[key] = json!("false");
        assert!(manifest.validate_data(&invalid).is_err());
    }
}

#[test]
fn style_tokens_are_scoped_and_row_widths_are_bounded() {
    for (node, key, values) in [
        (
            json!({"type":"text","id":"text","text":"Text"}),
            "variant",
            vec!["caption", "body", "title", "heading"],
        ),
        (
            json!({"type":"button","id":"button","label":"Refresh","action":"refresh"}),
            "variant",
            vec!["primary", "secondary", "quiet"],
        ),
        (
            json!({"type":"card","id":"card","children":[]}),
            "padding",
            vec!["none", "xs", "sm", "md", "lg"],
        ),
        (
            json!({"type":"row","id":"row","children":[]}),
            "align",
            vec!["start", "center", "end", "stretch"],
        ),
    ] {
        for token in values {
            let mut valid = node.clone();
            valid[key] = json!(token);
            parse(&document(valid)).unwrap();
        }
        for bad in [json!("unsupported"), binding("/message"), json!(true)] {
            let mut invalid = node.clone();
            invalid[key] = bad;
            assert!(parse(&document(invalid)).is_err());
        }
    }
    for width in [json!(80), json!(240), json!(640)] {
        parse(&document(
            json!({"type":"row","id":"row","children":[],"minItemWidth":width}),
        ))
        .unwrap();
    }
    for width in [json!(79), json!(641), json!(120.5), json!("240"), json!(-1)] {
        assert!(
            parse(&document(
                json!({"type":"row","id":"row","children":[],"minItemWidth":width})
            ))
            .is_err()
        );
    }
    for invalid in [
        json!({"type":"column","id":"column","children":[],"minItemWidth":240}),
        json!({"type":"badge","id":"badge","text":"Status","variant":"heading"}),
        json!({"type":"section","id":"section","title":"Title","children":[],"padding":"lg"}),
        json!({"type":"divider","id":"divider","children":[]}),
        json!({"type":"text","id":"text","text":"Text","disabled":true}),
    ] {
        assert!(parse(&document(invalid)).is_err());
    }
}

#[test]
fn supplemental_text_and_empty_states_use_checked_bindings() {
    for (node, key) in [
        (json!({"type":"card","id":"card","children":[]}), "title"),
        (json!({"type":"card","id":"card","children":[]}), "subtitle"),
        (
            json!({"type":"metric","id":"metric","label":"Checks","value":1}),
            "description",
        ),
        (table(), "emptyText"),
        (list(), "emptyText"),
    ] {
        let mut valid = node.clone();
        valid[key] = binding("/message");
        let manifest = parse(&document(valid)).unwrap();
        let mut populated = manifest.initial_data.clone();
        populated["rows"] = json!([{"id":"one","name":"One"}]);
        manifest.validate_data(&populated).unwrap();
        for bad in [json!(12), binding("/rows"), binding("/absent")] {
            let mut invalid = node.clone();
            invalid[key] = bad;
            assert!(parse(&document(invalid)).is_err(), "{key}");
        }
    }
}

#[test]
fn hidden_subtrees_still_validate_bindings_and_action_payloads() {
    let mut value = document(
        json!({"type":"card","id":"root","visible":false,"children":[
            {"type":"text","id":"message","text":binding("/message")}
        ]}),
    );
    value["dataSchema"]["required"] = json!(["tone", "visible", "disabled", "value", "rows"]);
    let manifest = parse(&value).unwrap();
    let mut invalid = manifest.initial_data.clone();
    invalid.as_object_mut().unwrap().remove("message");
    assert!(
        manifest
            .validate_data(&invalid)
            .unwrap_err()
            .to_string()
            .contains("does not exist")
    );
    value["view"]["children"] = json!([
        {"type":"button","id":"button","label":"Refresh","action":"refresh",
            "visible":false,"disabled":true,"payload":{"command":"unexpected"}}
    ]);
    assert!(parse(&value).is_err());
}

#[test]
fn hidden_supplemental_text_is_counted_against_the_shared_render_budget() {
    for (template, key) in [
        (json!({"type":"card","children":[]}), "subtitle"),
        (
            json!({"type":"metric","label":"Checks","value":1}),
            "description",
        ),
        (table(), "emptyText"),
        (list(), "emptyText"),
    ] {
        let children: Vec<_> = (0..9)
            .map(|index| {
                let mut node = template.clone();
                node["id"] = json!(format!("item-{index}"));
                node[key] = binding("/message");
                node
            })
            .collect();
        let manifest = parse(&document(json!({
            "type":"card","id":"root","visible":false,"children":children
        })))
        .unwrap();
        let mut data = manifest.initial_data.clone();
        data["message"] = json!("x".repeat(64 * 1024));
        let error = manifest.validate_data(&data).unwrap_err().to_string();
        assert!(error.contains("expanded view text"), "{key}: {error}");
    }
}

#[test]
fn editor_schema_exposes_scoped_extensions_without_weakening_unknown_fields() {
    let schema = schema_document();
    let nodes = schema["$defs"]["node"]["oneOf"].as_array().unwrap();
    let node = |kind: &str| {
        nodes
            .iter()
            .find(|node| {
                node["properties"]["type"]["enum"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|value| value == kind)
            })
            .unwrap()
    };
    for node in nodes {
        assert_eq!(node["additionalProperties"], false);
        assert_eq!(node["properties"]["visible"]["anyOf"][0]["type"], "boolean");
    }
    assert_eq!(node("card")["required"], json!(["type", "id", "children"]));
    assert_eq!(node("divider")["required"], json!(["type", "id"]));
    assert_eq!(node("row")["properties"]["minItemWidth"]["maximum"], 640);
    assert!(node("column")["properties"].get("minItemWidth").is_none());
    assert!(node("badge")["properties"].get("variant").is_none());
    assert_eq!(
        node("button")["properties"]["disabled"]["anyOf"][0]["type"],
        "boolean"
    );
    assert_eq!(
        node("text")["properties"]["tone"]["anyOf"][1]["$ref"],
        "#/$defs/binding"
    );
}
