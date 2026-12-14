//! Plan structure errors that name the field and what it accepts.
//!
//! A plan can hold values meant to stay private, such as literal query values,
//! so messages name the field's place in the plan and the expected form, never
//! the value found there. Field names and map keys are part of the plan's
//! structure and are kept.
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Deserialize a parsed plan. On failure, return `code` followed by the
/// failing field's path and a description of what it accepts.
pub(crate) fn deserialize<T: DeserializeOwned>(value: Value, code: &str) -> Result<T, String> {
    serde_path_to_error::deserialize(value).map_err(|error| {
        let path = error.path().to_string();
        let reason = describe(&error.inner().to_string());
        if path == "." || path.is_empty() {
            format!("{code}: {reason}")
        } else {
            format!("{code}: {path}: {reason}")
        }
    })
}

/// Rewrite a serde message without the value it found. Unknown messages are
/// codes or fixed texts from this crate's own deserializers.
fn describe(message: &str) -> String {
    for prefix in ["invalid type: ", "invalid value: "] {
        if let Some(rest) = message.strip_prefix(prefix)
            && let Some((found, expected)) = rest.split_once(", expected ")
        {
            return format!(
                "expected {}; found {}",
                expected_text(expected),
                kind(found)
            );
        }
    }
    if let Some(rest) = message.strip_prefix("unknown variant ")
        && let Some((_, expected)) = rest.split_once(", expected ")
    {
        return format!("unknown value; expected {expected}");
    }
    if let Some(rest) = message.strip_prefix("invalid length ")
        && let Some((length, expected)) = rest.split_once(", expected ")
    {
        // A derived struct also accepts an array of its fields; say object.
        if expected.starts_with("struct ") {
            return "expected an object; found an array".into();
        }
        return format!("expected {expected}; found {length} items");
    }
    if message.starts_with("data did not match any variant of untagged enum") {
        return "does not match any accepted form for this field".into();
    }
    match message {
        "fixture_declaration_invalid" => {
            "fixture_declaration_invalid: expected exactly {\"env\": \"ENV_VAR\", \"type\": TYPE}"
                .into()
        }
        "fixture_type_invalid" => "fixture_type_invalid: type must be one of string, integer, \
             number, boolean, array, object or null"
            .into(),
        "fixture_reference_invalid" => "fixture_reference_invalid: expected exactly \
             {\"fixture\": \"binding\"} naming a binding of 1-64 ASCII letters, digits, _, - or ."
            .into(),
        "fixture_assertion_invalid" => "fixture_assertion_invalid: expected exactly a pointer \
             and one of equals or equals_set"
            .into(),
        "fixture_pointer_invalid" => "fixture_pointer_invalid: expected a JSON Pointer such as \
             /data/id, at most 1024 bytes and 32 segments"
            .into(),
        "query_pair_fields_invalid" => "query_pair_fields_invalid: expected exactly \
             {\"name\": \"literal\", \"value\": ...}"
            .into(),
        other => other.into(),
    }
}

/// Serde's type names, in the words a plan author uses.
fn expected_text(expected: &str) -> String {
    match expected {
        "u8" => "a whole number from 0 to 255".into(),
        "u16" => "a whole number from 0 to 65535".into(),
        "u32" => "a whole number from 0 to 4294967295".into(),
        "u64" | "usize" => "a whole number, 0 or more".into(),
        "i8" | "i16" | "i32" | "i64" | "isize" => "a whole number".into(),
        "f32" | "f64" => "a number".into(),
        "a sequence" => "an array".into(),
        "a map" => "an object".into(),
        "a borrowed string" => "a string".into(),
        other if other.starts_with("struct ") => "an object".into(),
        other => other.into(),
    }
}

/// The kind of value serde found, without the value itself.
fn kind(found: &str) -> &'static str {
    const KINDS: [(&str, &str); 12] = [
        ("a negative number", "a negative number"),
        (
            "a number with more",
            "a number with more than 6 decimal places",
        ),
        ("floating point", "a number with a fraction"),
        ("integer", "a whole number"),
        ("string", "a string"),
        ("boolean", "true or false"),
        ("map", "an object"),
        ("sequence", "an array"),
        ("null", "null"),
        ("unit", "null"),
        ("char", "a string"),
        ("Option value", "a value"),
    ];
    KINDS
        .iter()
        .find(|(prefix, _)| found.starts_with(prefix))
        .map_or("a value of another kind", |(_, kind)| kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Plan {
        phases: Vec<Phase>,
        limit: Option<u32>,
        names: Option<Vec<String>>,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Phase {
        name: String,
        rates: std::collections::BTreeMap<String, u32>,
    }

    fn error(value: Value) -> String {
        deserialize::<Plan>(value, "invalid_plan").unwrap_err()
    }

    #[test]
    fn errors_name_the_path_and_the_accepted_form() {
        assert_eq!(
            error(json!({"phases":[{"name":"a","rates":{"load":0.25}}]})),
            "invalid_plan: phases[0].rates.load: expected a whole number from 0 to 4294967295; \
             found a number with a fraction"
        );
        assert_eq!(
            error(json!({"phases":[], "limit": "ten"})),
            "invalid_plan: limit: expected a whole number from 0 to 4294967295; found a string"
        );
        assert_eq!(
            error(json!({"phases":[{"name":"a","rates":{},"rate":1}]})),
            "invalid_plan: phases[0].rate: unknown field `rate`, expected `name` or `rates`"
        );
        assert_eq!(
            error(json!({"phases":[{"rates":{}}]})),
            "invalid_plan: phases[0]: missing field `name`"
        );
        assert_eq!(
            error(json!({"phases":{}})),
            "invalid_plan: phases: expected an array; found an object"
        );
        assert_eq!(
            error(json!([])),
            "invalid_plan: expected an object; found an array"
        );
    }

    #[test]
    fn errors_never_repeat_the_value_found() {
        for value in [
            json!({"phases":[], "limit": "private-sentinel"}),
            json!({"phases":[], "limit": -987_654_321}),
            json!({"phases":[], "limit": 98_765_432_100_u64}),
            json!({"phases":[], "names": "private-sentinel"}),
            json!({"phases":[], "names": [true]}),
            json!({"phases":[{"name": 987_654_321, "rates": {}}]}),
        ] {
            let message = error(value);
            assert!(!message.contains("private-sentinel"), "{message}");
            assert!(!message.contains("98765"), "{message}");
            assert!(!message.contains("987654321"), "{message}");
        }
    }
}
