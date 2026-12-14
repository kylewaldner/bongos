//! Rows of the settings editor, derived from the settings JSON schema.

use serde_json::{Map, Value};
use settings_content::ui_meta::ValueKind;

use crate::types::{
    Choice, Control, DefaultShown, KeySource, PathSegment, RowSpec, SettingMeta, SettingPath,
};

type Object = Map<String, Value>;

/// How many `$ref` and single-alternative wrappers one schema may unwrap before it is called
/// recursive.
const MAX_UNWRAP: usize = 64;

const RECURSIVE: &str = "recursive";

/// Derives the rows of the settings editor from the settings schema, in schema property order.
///
/// Every leaf setting gets one row; an object with fields gets no row of its own, its fields do.
/// `defaults` is the parsed default settings file; a value found there at a row's path is the
/// default the row shows.
///
/// A property marked `x-hidden` gets no row at all. Its reason is still in the schema, where
/// [`SettingMeta::from_schema`] reads it, so a coverage check can tell hidden settings from
/// missing ones.
pub fn rows(schema: &Value, defaults: &Value) -> Vec<RowSpec> {
    let walk = Walk {
        root: schema,
        defaults,
    };
    let mut refs = Vec::new();
    let mut out = Vec::new();
    let Ok(root) = walk.normalize(schema, &mut refs) else {
        return out;
    };
    let Some(properties) = fields(&root) else {
        return out;
    };
    for (key, property) in properties {
        let place = Place {
            path: SettingPath::keys(&[key]),
            section: None,
            label: humanize(key),
            refs: refs.clone(),
        };
        walk.node(property, &place, &mut out);
    }
    out
}

struct Walk<'a> {
    root: &'a Value,
    defaults: &'a Value,
}

/// Where a schema node sits: its path, the section and label it inherits, and the `$ref`s
/// already followed on the way to it (to catch recursive types).
#[derive(Clone)]
struct Place {
    path: SettingPath,
    section: Option<String>,
    label: String,
    refs: Vec<String>,
}

impl Place {
    fn child(&self, segment: PathSegment, label: String) -> Place {
        let mut path = self.path.clone();
        path.push(segment);
        Place {
            path,
            section: self.section.clone(),
            label,
            refs: self.refs.clone(),
        }
    }
}

impl Walk<'_> {
    /// Emits the rows of one schema node: its fields' rows when it is an object with fields,
    /// otherwise one row.
    fn node(&self, schema: &Value, place: &Place, out: &mut Vec<RowSpec>) {
        let mut refs = place.refs.clone();
        let object = match self.normalize(schema, &mut refs) {
            Ok(object) => object,
            Err(reason) => {
                let meta = SettingMeta::from_schema(schema).unwrap_or_default();
                if meta.hidden.is_none() {
                    let raw = schema.as_object().cloned().unwrap_or_default();
                    out.push(self.row(place, &raw, meta, Control::Unsupported(reason)));
                }
                return;
            }
        };
        let meta = meta_of(&object);
        if meta.hidden.is_some() {
            return;
        }
        let here = Place {
            path: place.path.clone(),
            section: meta.section.clone().or_else(|| place.section.clone()),
            label: meta.label.clone().unwrap_or_else(|| place.label.clone()),
            refs,
        };
        if let Some(properties) = fields(&object) {
            for (key, property) in properties {
                let child = here.child(PathSegment::Key(key.clone()), humanize(key));
                self.node(property, &child, out);
            }
            return;
        }
        let control = self.control(&object, &meta, &here);
        out.push(self.row(&here, &object, meta, control));
    }

    fn row(&self, place: &Place, object: &Object, meta: SettingMeta, control: Control) -> RowSpec {
        let section = meta
            .section
            .clone()
            .or_else(|| place.section.clone())
            .unwrap_or_else(|| top_section(&place.path));
        let description = object
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        RowSpec {
            path: place.path.clone(),
            section,
            label: meta.label.clone().unwrap_or_else(|| place.label.clone()),
            description,
            control,
            default: self.default_shown(&place.path, object, &meta),
            meta,
        }
    }

    /// The default file's value beats the schema's `default`, which beats `x-follows`. A null
    /// default on a setting that follows another one shows as following it.
    fn default_shown(
        &self,
        path: &SettingPath,
        object: &Object,
        meta: &SettingMeta,
    ) -> DefaultShown {
        let value = self
            .default_file_value(path)
            .or_else(|| object.get("default").cloned());
        match (value, &meta.follows) {
            (None | Some(Value::Null), Some(follows)) => DefaultShown::Follows(follows.clone()),
            (Some(value), _) => DefaultShown::Value(value),
            (None, None) => DefaultShown::Missing,
        }
    }

    /// The value at `path` in the default file. Paths through lists and maps have none. A null
    /// where the path goes on, such as an unset group of settings, is the default of everything
    /// below it.
    fn default_file_value(&self, path: &SettingPath) -> Option<Value> {
        let mut current = self.defaults;
        for segment in &path.0 {
            match segment {
                PathSegment::Item | PathSegment::AnyKey => return None,
                PathSegment::Key(_) if current.is_null() => return Some(Value::Null),
                PathSegment::Key(key) => current = current.get(key)?,
            }
        }
        Some(current.clone())
    }

    fn control(&self, object: &Object, meta: &SettingMeta, place: &Place) -> Control {
        let kind = type_name(object);
        if kind == Some("array") {
            return self.array_control(object, meta, place);
        }
        if kind == Some("object") || (kind.is_none() && object.contains_key("additionalProperties"))
        {
            return self.object_control(object, meta, place);
        }
        if let Some(from) = meta.choices_from {
            return Control::RuntimeDropdown(from);
        }
        if let Some(choices) = choices(object) {
            return Control::Dropdown(choices);
        }
        if let Some(alternatives) = alternatives(object) {
            return self.variant(alternatives, place);
        }
        match kind {
            Some("boolean") => Control::Switch,
            Some("integer") => number(object, true),
            Some("number") => number(object, false),
            Some("string") => text_control(meta),
            Some(other) => Control::Unsupported(format!("type {other}")),
            None if object.get("type").is_some_and(Value::is_array) => {
                Control::Unsupported("several types".into())
            }
            None => Control::Unsupported("no type".into()),
        }
    }

    fn array_control(&self, object: &Object, meta: &SettingMeta, place: &Place) -> Control {
        if let Some(from) = meta.choices_from {
            return Control::RuntimeDropdown(from);
        }
        let Some(items) = object.get("items") else {
            return Control::Unsupported("array without items".into());
        };
        let mut refs = place.refs.clone();
        let item_object = match self.normalize(items, &mut refs) {
            Ok(item_object) => item_object,
            Err(reason) => return Control::Unsupported(reason),
        };
        if let Some(from) = meta_of(&item_object).choices_from {
            return Control::RuntimeDropdown(from);
        }
        if let Some(choices) = choices(&item_object) {
            return Control::MultiSelect(choices);
        }
        let mut item = Vec::new();
        self.node(
            items,
            &place.child(PathSegment::Item, place.label.clone()),
            &mut item,
        );
        Control::List { item }
    }

    fn object_control(&self, object: &Object, meta: &SettingMeta, place: &Place) -> Control {
        let Some(value_schema) = object.get("additionalProperties").filter(|v| v.is_object())
        else {
            return Control::Unsupported("object without fields".into());
        };
        let keys = if let Some(from) = meta.choices_from {
            KeySource::Runtime(from)
        } else if let Some(choices) = self.key_choices(object, place) {
            KeySource::Fixed(choices)
        } else {
            KeySource::Free
        };
        let mut value = Vec::new();
        let value_place = place.child(PathSegment::AnyKey, place.label.clone());
        self.node(value_schema, &value_place, &mut value);
        Control::Keyed { keys, value }
    }

    /// The choices of a map's `propertyNames`, when they are an enum.
    fn key_choices(&self, object: &Object, place: &Place) -> Option<Vec<Choice>> {
        let names = object.get("propertyNames")?;
        let names = self.normalize(names, &mut place.refs.clone()).ok()?;
        choices(&names)
    }

    /// Several alternatives: each gets a choice named after its title or type.
    fn variant(&self, alternatives: &[Value], place: &Place) -> Control {
        let mut variants = Vec::new();
        for (index, alternative) in alternatives.iter().enumerate() {
            let mut refs = place.refs.clone();
            let (name, control) = match self.normalize(alternative, &mut refs) {
                Ok(object) => {
                    let inner = Place {
                        refs,
                        ..place.clone()
                    };
                    let control = if let Some(properties) = fields(&object) {
                        let mut group = Vec::new();
                        for (key, property) in properties {
                            let child = inner.child(PathSegment::Key(key.clone()), humanize(key));
                            self.node(property, &child, &mut group);
                        }
                        // The only field of an alternative, such as `{ "program": "..." }` for a
                        // newtype variant, is described by the alternative itself.
                        if let [only] = group.as_mut_slice()
                            && only.description.trim().is_empty()
                            && let Some(text) = object.get("description").and_then(Value::as_str)
                        {
                            only.description = text.to_string();
                        }
                        Control::Group(group)
                    } else {
                        self.control(&object, &meta_of(&object), &inner)
                    };
                    (alternative_name(&object, index), control)
                }
                Err(reason) => (
                    format!("option {}", index + 1),
                    Control::Unsupported(reason),
                ),
            };
            let choice = Choice {
                value: name.clone(),
                label: name,
            };
            variants.push((choice, control));
        }
        Control::Variant(variants)
    }

    /// Follows `$ref`s and unwraps `anyOf`/`oneOf`/`allOf` lists that hold one non-null
    /// alternative, so `Option<T>` reads as `T`. Keys written next to a `$ref` or a wrapper win
    /// over the keys of what it points to. Null is also dropped from `type` lists and enums.
    fn normalize(&self, schema: &Value, refs: &mut Vec<String>) -> Result<Object, String> {
        let Some(object) = schema.as_object() else {
            return Err("not a schema object".into());
        };
        let mut object = object.clone();
        for _ in 0..MAX_UNWRAP {
            if let Some(reference) = object.remove("$ref") {
                let target = self.resolve(&reference, refs)?;
                object = overlay(target, object);
            } else if let Some(single) = take_single_alternative(&mut object) {
                let Some(inner) = single.as_object() else {
                    return Err("not a schema object".into());
                };
                object = overlay(inner.clone(), object);
            } else {
                drop_null(&mut object);
                return Ok(object);
            }
        }
        Err(RECURSIVE.into())
    }

    fn resolve(&self, reference: &Value, refs: &mut Vec<String>) -> Result<Object, String> {
        let Some(text) = reference.as_str() else {
            return Err("$ref is not a string".into());
        };
        let (group, name) = ["$defs", "definitions"]
            .iter()
            .find_map(|group| {
                let name = text
                    .strip_prefix("#/")?
                    .strip_prefix(group)?
                    .strip_prefix('/')?;
                Some((*group, name.replace("~1", "/").replace("~0", "~")))
            })
            .ok_or_else(|| format!("unknown reference {text}"))?;
        if refs.iter().any(|seen| seen == text) {
            return Err(RECURSIVE.into());
        }
        refs.push(text.to_string());
        self.root
            .get(group)
            .and_then(|definitions| definitions.get(&name))
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| format!("missing definition {text}"))
    }
}

/// `base` with every key of `top` written over it. The `properties` of both are merged field by
/// field, because the settings schema writes the defaults of a field's own fields next to a
/// `$ref`, as `properties` that hold nothing but `default`.
fn overlay(mut base: Object, top: Object) -> Object {
    for (key, value) in top {
        match (key.as_str(), base.remove(&key), value) {
            ("properties", Some(Value::Object(below)), Value::Object(above)) => {
                let mut merged = below;
                for (name, property) in above {
                    let property = match (merged.remove(&name), property) {
                        (Some(Value::Object(below)), Value::Object(above)) => {
                            Value::Object(overlay(below, above))
                        }
                        (_, property) => property,
                    };
                    merged.insert(name, property);
                }
                base.insert(key, Value::Object(merged));
            }
            (_, _, value) => {
                base.insert(key, value);
            }
        }
    }
    base
}

fn is_null_schema(schema: &Value) -> bool {
    schema.get("type").and_then(Value::as_str) == Some("null")
        || schema.get("const").is_some_and(Value::is_null)
}

/// Removes a wrapper list that holds one non-null alternative and returns that alternative.
/// Null alternatives are dropped from a longer list.
fn take_single_alternative(object: &mut Object) -> Option<Value> {
    for key in ["anyOf", "oneOf", "allOf"] {
        let Some(Value::Array(alternatives)) = object.get(key) else {
            continue;
        };
        let kept: Vec<Value> = alternatives
            .iter()
            .filter(|alternative| !is_null_schema(alternative))
            .cloned()
            .collect();
        if kept.len() == 1 {
            object.remove(key);
            return kept.into_iter().next();
        }
        if !kept.is_empty() && kept.len() < alternatives.len() {
            object.insert(key.to_string(), Value::Array(kept));
        }
    }
    None
}

fn drop_null(object: &mut Object) {
    if let Some(Value::Array(types)) = object.get_mut("type") {
        types.retain(|kind| kind.as_str() != Some("null"));
        if types.len() == 1 {
            let kind = types.remove(0);
            object.insert("type".into(), kind);
        }
    }
    if let Some(Value::Array(values)) = object.get_mut("enum") {
        values.retain(|value| !value.is_null());
    }
}

fn meta_of(object: &Object) -> SettingMeta {
    SettingMeta::from_schema(&Value::Object(object.clone())).unwrap_or_default()
}

/// The fields of an object schema, when it has any.
fn fields(object: &Object) -> Option<&Object> {
    object
        .get("properties")
        .and_then(Value::as_object)
        .filter(|properties| !properties.is_empty())
        .filter(|properties| !properties.values().all(only_defaults))
}

/// Whether a property holds nothing but a `default` and properties that do the same. The
/// settings schema writes the defaults of a field's fields like that next to the alternatives
/// of a field, which has no fields of its own to show.
fn only_defaults(property: &Value) -> bool {
    let Some(object) = property.as_object() else {
        return false;
    };
    object.iter().all(|(key, value)| match key.as_str() {
        "default" => true,
        "properties" => value
            .as_object()
            .is_some_and(|properties| properties.values().all(only_defaults)),
        _ => false,
    })
}

fn type_name(object: &Object) -> Option<&str> {
    object.get("type").and_then(Value::as_str)
}

fn alternatives(object: &Object) -> Option<&[Value]> {
    ["anyOf", "oneOf"].iter().find_map(|key| {
        object
            .get(*key)
            .and_then(Value::as_array)
            .filter(|alternatives| !alternatives.is_empty())
            .map(Vec::as_slice)
    })
}

/// The choices of a string enum, written either as `enum` or as alternatives of single
/// constants.
fn choices(object: &Object) -> Option<Vec<Choice>> {
    if let Some(Value::Array(values)) = object.get("enum") {
        let names: Option<Vec<&str>> = values.iter().map(Value::as_str).collect();
        return names.filter(|names| !names.is_empty()).map(fold_choices);
    }
    let names: Option<Vec<&str>> = alternatives(object)?.iter().map(constant).collect();
    names.map(fold_choices)
}

fn constant(schema: &Value) -> Option<&str> {
    if let Some(value) = schema.get("const") {
        return value.as_str();
    }
    match schema.get("enum") {
        Some(Value::Array(values)) if values.len() == 1 => values[0].as_str(),
        _ => None,
    }
}

/// One choice per name, folding names that differ only by case into the first one seen.
fn fold_choices(names: Vec<&str>) -> Vec<Choice> {
    let mut choices: Vec<Choice> = Vec::new();
    for name in names {
        let folded = name.to_lowercase();
        if choices
            .iter()
            .all(|choice| choice.value.to_lowercase() != folded)
        {
            choices.push(Choice {
                value: name.to_string(),
                label: humanize(name),
            });
        }
    }
    choices
}

/// The name of a variant's alternative: its title, else the constant it holds, else the only
/// key of its object, else its type.
fn alternative_name(object: &Object, index: usize) -> String {
    let only_key = fields(object)
        .filter(|properties| properties.len() == 1)
        .and_then(|properties| properties.keys().next())
        .map(String::as_str);
    object
        .get("title")
        .and_then(Value::as_str)
        .or_else(|| object.get("const").and_then(Value::as_str))
        .or(only_key)
        .or_else(|| type_name(object))
        .map(str::to_string)
        .unwrap_or_else(|| format!("option {}", index + 1))
}

fn number(object: &Object, integer: bool) -> Control {
    Control::Number {
        integer,
        min: object.get("minimum").and_then(Value::as_f64),
        max: object.get("maximum").and_then(Value::as_f64),
    }
}

fn text_control(meta: &SettingMeta) -> Control {
    match meta.kind {
        Some(ValueKind::File) => Control::Path { folder: false },
        Some(ValueKind::Folder) => Control::Path { folder: true },
        kind => Control::Text { kind },
    }
}

fn top_section(path: &SettingPath) -> String {
    match path.0.first() {
        Some(PathSegment::Key(key)) => humanize(key),
        _ => String::new(),
    }
}

/// Turns a key into words: `terminal_font_size` and `terminalFontSize` both read
/// "Terminal font size". A word in capitals (`VSCode` gives "VS code") keeps them.
fn humanize(key: &str) -> String {
    let mut out = String::new();
    for (index, word) in words(key).iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let acronym = word.chars().count() > 1 && !word.chars().any(char::is_lowercase);
        if acronym {
            out.push_str(word);
        } else if index == 0 {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                out.push_str(&chars.as_str().to_lowercase());
            }
        } else {
            out.push_str(&word.to_lowercase());
        }
    }
    out
}

/// Splits on `_`, `-`, `.` and spaces, and before a capital that starts a new word.
fn words(key: &str) -> Vec<String> {
    let chars: Vec<char> = key.chars().collect();
    let mut words = Vec::new();
    let mut word = String::new();
    for (index, &c) in chars.iter().enumerate() {
        if matches!(c, '_' | '-' | '.' | ' ') {
            words.push(std::mem::take(&mut word));
            continue;
        }
        if c.is_uppercase() && !word.is_empty() {
            let previous = chars[index - 1];
            let next_is_lower = chars.get(index + 1).is_some_and(|n| n.is_lowercase());
            if !previous.is_uppercase() || next_is_lower {
                words.push(std::mem::take(&mut word));
            }
        }
        word.push(c);
    }
    words.push(word);
    words.retain(|word| !word.is_empty());
    words
}
