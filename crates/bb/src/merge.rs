//! Putting together two servers' records after both were in charge for a while.
//!
//! Each side is compared with how things stood when the stand-in took over, so it is known
//! which of them changed an entry. A change made on either side is kept, removals included.
//! Only if both changed the very same thing does the stand-in's win (it served last).

use serde_json::{Map, Value};

/// Merge one file's text. `None`: the file should not exist. Text that isn't JSON is taken
/// whole.
pub fn texts(base: Option<&str>, mine: Option<&str>, theirs: Option<&str>) -> Option<String> {
    if mine == theirs || theirs == base {
        return mine.map(String::from);
    }
    if mine == base {
        return theirs.map(String::from);
    }
    let parse = |t: Option<&str>| t.and_then(|t| serde_json::from_str::<Value>(t).ok());
    match (parse(mine), parse(theirs)) {
        (Some(m), Some(t)) => values(parse(base).as_ref(), Some(&m), Some(&t))
            .and_then(|v| serde_json::to_string_pretty(&v).ok()),
        _ => theirs.or(mine).map(String::from),
    }
}

/// Something signed is one piece: taking parts from two versions would break the signature.
fn signed(v: &Value) -> bool {
    v.get("sig").is_some()
}

/// What makes two list entries "the same one".
fn identity(v: &Value) -> String {
    match v.get("id").or_else(|| v.get("name")) {
        Some(k) if !signed(v) => k.to_string(),
        _ => v.to_string(),
    }
}

fn values(base: Option<&Value>, mine: Option<&Value>, theirs: Option<&Value>) -> Option<Value> {
    if mine == theirs || theirs == base {
        return mine.cloned();
    }
    if mine == base {
        return theirs.cloned();
    }
    match (mine, theirs) {
        (Some(Value::Object(m)), Some(Value::Object(t)))
            if !signed(mine.unwrap()) && !signed(theirs.unwrap()) =>
        {
            let b = base.and_then(Value::as_object);
            let mut out = Map::new();
            for k in m.keys().chain(t.keys().filter(|k| !m.contains_key(*k))) {
                if let Some(v) = values(b.and_then(|b| b.get(k)), m.get(k), t.get(k)) {
                    out.insert(k.clone(), v);
                }
            }
            Some(Value::Object(out))
        }
        (Some(Value::Array(m)), Some(Value::Array(t))) => {
            let b = base.and_then(Value::as_array);
            let find =
                |list: &'_ [Value], id: &str| list.iter().find(|v| identity(v) == id).cloned();
            let mut seen = std::collections::HashSet::new();
            let mut out = vec![];
            for v in m.iter().chain(t.iter()) {
                let id = identity(v);
                if !seen.insert(id.clone()) {
                    continue;
                }
                let was = b.and_then(|b| find(b, &id));
                let (here, there) = (find(m, &id), find(t, &id));
                out.extend(values(was.as_ref(), here.as_ref(), there.as_ref()));
            }
            Some(Value::Array(out))
        }
        // One side removed what the other changed: the removal stands.
        (None, _) if base.is_some() => None,
        (_, None) if base.is_some() => None,
        _ => theirs.or(mine).cloned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn merged(base: Value, mine: Value, theirs: Value) -> Value {
        let t = |v: &Value| v.to_string();
        serde_json::from_str(&texts(Some(&t(&base)), Some(&t(&mine)), Some(&t(&theirs))).unwrap())
            .unwrap()
    }

    #[test]
    fn a_change_or_removal_on_either_side_is_kept() {
        let base = json!([{"id": "laptop"}, {"id": "phone"}]);
        // The laptop was removed on one server while the other added a tablet.
        let mine = json!([{"id": "phone"}]);
        let theirs = json!([{"id": "laptop"}, {"id": "phone"}, {"id": "tablet"}]);
        assert_eq!(
            merged(base.clone(), mine.clone(), theirs.clone()),
            json!([{"id": "phone"}, {"id": "tablet"}])
        );
        assert_eq!(
            merged(base, theirs, mine),
            json!([{"id": "phone"}, {"id": "tablet"}])
        );
    }

    #[test]
    fn entries_are_merged_one_by_one_and_signed_ones_stay_whole() {
        let base = json!({"machines": {"a": {"seen": 1}}, "revoked": []});
        let mine = json!({"machines": {"a": {"seen": 1}, "b": {"seen": 2}}, "revoked": ["x"]});
        let theirs = json!({"machines": {"a": {"seen": 9}}, "revoked": ["y"]});
        assert_eq!(
            merged(base, mine, theirs),
            json!({"machines": {"a": {"seen": 9}, "b": {"seen": 2}}, "revoked": ["x", "y"]})
        );
        assert_eq!(
            merged(
                json!({"v": 1, "sig": "a"}),
                json!({"v": 2, "sig": "b"}),
                json!({"v": 3, "sig": "c"})
            ),
            json!({"v": 3, "sig": "c"})
        );
    }
}
