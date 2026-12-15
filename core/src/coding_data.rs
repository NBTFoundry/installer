// SPDX-License-Identifier: MPL-2.0
//! Generic coding data mechanics. Field lists and transition rules belong to actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    pub function: String,
    pub target: String,
    pub value: String,
}

pub fn token(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn matches(target: &str, function: &str) -> bool {
    let parts: Vec<_> = target.split('.').collect();
    parts.len() <= 2 && parts.iter().all(|p| token(p)) && parts.contains(&function)
}

pub fn parse(output: &[u8], fields: &[String]) -> Result<Vec<Value>, String> {
    if output.len() > 32768
        || fields.is_empty()
        || fields.len() > 32
        || fields.iter().any(|f| !token(f))
        || fields
            .iter()
            .enumerate()
            .any(|(i, f)| fields[..i].contains(f))
    {
        return Err("invalid coding data".into());
    }
    let text = std::str::from_utf8(output).map_err(|_| "invalid coding text")?;
    let mut found = Vec::<Value>::new();
    for line in text.lines() {
        let Some(at) = line.find("setc ") else {
            continue;
        };
        let Some((target, value)) = line[at + 5..].trim().split_once('=') else {
            continue;
        };
        let (target, value) = (target.trim(), value.trim());
        let matching: Vec<_> = fields.iter().filter(|f| matches(target, f)).collect();
        if matching.is_empty() {
            continue;
        }
        if matching.len() != 1 {
            return Err("ambiguous coding target".into());
        }
        let function = matching[0];
        if !token(value) {
            return Err(format!("unexpected value for {function}: {value:?}"));
        }
        if found.iter().any(|v| v.function == *function) {
            return Err(format!("{function} appears twice"));
        }
        found.push(Value {
            function: function.clone(),
            target: target.into(),
            value: value.into(),
        });
    }
    let missing: Vec<_> = fields
        .iter()
        .filter(|f| !found.iter().any(|v| v.function == **f))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(format!("no value for {}", missing.join(", ")));
    }
    found.sort_by_key(|v| fields.iter().position(|f| *f == v.function));
    Ok(found)
}

/// The coding shell's commands that set `values`; with `save`, `store` too,
/// which writes the head unit's coding: refused while coding writes are off
/// (`coding::writes`), whatever the actions ask. Without `save` it is only
/// text (the installer's backup file).
pub fn serialize(values: &[Value], save: bool) -> Result<Vec<u8>, &'static str> {
    if save && !crate::coding::writes() {
        return Err("coding writes are off");
    }
    if values.is_empty()
        || values.len() > 32
        || values.iter().enumerate().any(|(i, v)| {
            !token(&v.function)
                || !matches(&v.target, &v.function)
                || !token(&v.value)
                || values[..i]
                    .iter()
                    .any(|p| p.function == v.function || p.target == v.target)
        })
    {
        return Err("invalid coding data");
    }
    let mut text = values
        .iter()
        .map(|v| format!("setc {}={}\n", v.target, v.value))
        .collect::<String>();
    if save {
        text.push_str("store\ngetlast\nexit\n");
    }
    Ok(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fields_are_supplied_by_the_action_and_values_are_bounded() {
        let writes = crate::coding::test_writes::hold(false);
        let fields = vec!["NEW_FIELD".into()];
        let values = parse(b"syset:>setc HMI.NEW_FIELD=NICHT_AKTIV\n", &fields).unwrap();
        // Coding writes are off: no script that stores, only the backup text.
        assert_eq!(serialize(&values, true), Err("coding writes are off"));
        assert_eq!(
            serialize(&values, false).unwrap(),
            b"setc HMI.NEW_FIELD=NICHT_AKTIV\n"
        );
        writes.set(true);
        assert_eq!(
            serialize(&values, true).unwrap(),
            b"setc HMI.NEW_FIELD=NICHT_AKTIV\nstore\ngetlast\nexit\n"
        );
        assert!(parse(b"setc NEW_FIELD=AKTIV;store\n", &fields).is_err());
        assert!(parse(b"setc NEW_FIELD=AKTIV\nsetc NEW_FIELD=AKTIV\n", &fields).is_err());
        assert!(
            parse(
                b"setc NEW_FIELD=AKTIV\n",
                &["NEW_FIELD".into(), "NEW_FIELD".into()]
            )
            .is_err()
        );
        let mut bad = values;
        bad[0].target = "HMI.NEW_FIELD;store".into();
        assert!(serialize(&bad, true).is_err());
    }
}
