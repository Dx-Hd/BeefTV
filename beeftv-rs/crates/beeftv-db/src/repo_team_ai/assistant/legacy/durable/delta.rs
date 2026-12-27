//! Chord persists decoded tuples (the wire dictionary is never stored). Fail
//! closed on unknown verbs so a partial reconstruction cannot look up to date.
use serde_json::Value;

fn index(key: &Value) -> Option<usize> {
    usize::try_from(key.as_u64()?).ok()
}

fn field(key: &Value) -> Option<String> {
    match key.as_str() {
        Some("__proto__" | "prototype" | "constructor") => None,
        Some(key) => Some(key.to_string()),
        None => Some(index(key)?.to_string()),
    }
}

fn target<'a>(mut value: &'a mut Value, path: &[Value]) -> Option<&'a mut Value> {
    for key in path {
        value = match value {
            Value::Object(obj) => obj.get_mut(&field(key)?)?,
            Value::Array(items) => items.get_mut(index(key)?)?,
            _ => return None,
        };
    }
    Some(value)
}

fn assign(root: &mut Value, path: &[Value], value: Option<Value>, work: &mut usize) -> Option<()> {
    let (key, parent) = path.split_last()?;
    match target(root, parent)? {
        Value::Object(obj) => {
            let name = field(key)?;
            if let Some(value) = value {
                obj.insert(name, value);
            } else {
                obj.remove(&name);
            }
        }
        Value::Array(items) => {
            let i = index(key)?;
            match value {
                Some(value) if i == items.len() => items.push(value),
                Some(value) => *items.get_mut(i)? = value,
                None if i < items.len() => {
                    *work = work.checked_sub(items.len() - i)?;
                    items.remove(i);
                }
                _ => return None,
            }
        }
        _ => return None,
    }
    Some(())
}

fn reorder(items: &mut [Value], order: &[Value]) -> Option<()> {
    if order.len() != items.len() {
        return None;
    }
    let mut seen = vec![false; items.len()];
    let mut sorted = Vec::with_capacity(items.len());
    for key in order {
        let i = index(key)?;
        if std::mem::replace(seen.get_mut(i)?, true) {
            return None;
        }
        sorted.push(items[i].take());
    }
    items.swap_with_slice(&mut sorted);
    Some(())
}

fn apply_one(root: &mut Value, op: &mut [Value], work: &mut usize) -> Option<()> {
    let (code, args) = op.split_first_mut()?;
    let code = code.as_str()?;
    let (key, rest) = args.split_first_mut()?;
    if code == "r" && rest.is_empty() {
        *root = key.take();
        return Some(());
    }
    let path = key.as_array()?.as_slice();
    if path.len() > 64 || (path.is_empty() && !matches!(code, "p" | "m")) {
        return None;
    }
    match (code, rest) {
        ("s", [value]) => assign(root, path, Some(value.take()), work)?,
        ("d", []) => assign(root, path, None, work)?,
        ("a", [suffix]) => {
            let Value::String(text) = target(root, path)? else {
                return None;
            };
            text.push_str(suffix.as_str()?);
        }
        ("t", [units]) => {
            let Value::String(text) = target(root, path)? else {
                return None;
            };
            *work = work.checked_sub(text.len())?;
            // JS slice operates on UTF-16 code units, including surrogate pairs.
            let rest: Vec<u16> = text.encode_utf16().skip(index(units)?).collect();
            *text = String::from_utf16(&rest).ok()?;
        }
        ("p", [start, remove, insert]) => {
            let items = target(root, path)?.as_array_mut()?;
            let start = index(start)?.min(items.len());
            let end = start.saturating_add(index(remove)?).min(items.len());
            *work = work.checked_sub(items.len() - start)?;
            items.splice(start..end, std::mem::take(insert.as_array_mut()?));
        }
        ("m", [order]) => reorder(target(root, path)?.as_array_mut()?, order.as_array()?)?,
        _ => return None,
    }
    Some(())
}

pub(super) fn apply(root: &mut Value, mut ops: Value, work: &mut usize) -> Option<()> {
    for op in ops.as_array_mut()? {
        // Bound repeated front removals or trims even for small input files.
        *work = work.checked_sub(1024)?;
        apply_one(root, op.as_array_mut()?, work)?;
    }
    Some(())
}
