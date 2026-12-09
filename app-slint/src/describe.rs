//! Turning a screen description from the daemon into things to draw, and a filled-in
//! action into a request. No window code and no network code: plain data in, plain data out,
//! so it can be tested without a display.
//!
//! The format is documented in `docs/SCREEN_DESCRIPTIONS.md`. Two rules from it matter here:
//!
//! * A block kind this app does not know becomes a visible "cannot draw" line. It is never
//!   skipped, because a screen with a missing part looks like a screen with nothing there.
//! * An action is sent exactly as the daemon described it. The only thing this app adds is
//!   what the operator typed, placed where the description says (`{"$field": "<name>"}`).

use std::collections::HashMap;

use serde_json::Value;

/// The vocabulary version this app draws. Compiled from the same constant as the daemon.
pub const VOCABULARY: u32 = hestia_wire::SCREEN_VOCABULARY;

/// One entry of the navigation list.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenEntry {
    pub id: String,
    pub title: String,
    pub group: String,
    pub order: u64,
}

/// Something waiting on the operator, shown on every screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Attention {
    pub severity: String,
    pub text: String,
    pub screen: String,
    pub params: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Manifest {
    pub vocabulary: u64,
    pub screens: Vec<ScreenEntry>,
    pub attention: Vec<Attention>,
}

fn s(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

pub fn parse_manifest(v: &Value) -> Manifest {
    let mut screens: Vec<ScreenEntry> = arr(v, "screens")
        .iter()
        .filter(|x| !s(x, "id").is_empty())
        .map(|x| ScreenEntry {
            id: s(x, "id"),
            title: match s(x, "title") {
                t if t.is_empty() => s(x, "id"),
                t => t,
            },
            group: s(x, "group"),
            order: x.get("order").and_then(Value::as_u64).unwrap_or(u64::MAX),
        })
        .collect();
    // Stable: screens with the same order keep the daemon's sequence.
    screens.sort_by_key(|e| e.order);
    let attention = arr(v, "attention")
        .iter()
        .map(|a| Attention {
            severity: s(a, "severity"),
            text: s(a, "text"),
            screen: s(a, "screen"),
            params: a
                .get("params")
                .and_then(Value::as_object)
                .map(|m| m.iter().map(|(k, v)| (k.clone(), value_text(v))).collect())
                .unwrap_or_default(),
        })
        .collect();
    Manifest {
        vocabulary: v.get("vocabulary").and_then(Value::as_u64).unwrap_or(0),
        screens,
        attention,
    }
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(x) => x.clone(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    Text,
    Secret,
    Number,
    Bool,
    Select,
    List,
    /// Several lines of `KEY=VALUE`, sent as an object.
    Map,
    /// A type this app does not know. An action that needs one is refused, not guessed at.
    Unknown(String),
}

/// Where an editor's starting values come from: a GET on one of the daemon's own routes,
/// made when the operator opens the editor (never before), and which fields it fills.
#[derive(Debug, Clone, PartialEq)]
pub struct Prefill {
    pub path: String,
    /// (field name, JSON pointer into the route's answer)
    pub fields: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldSpec {
    pub name: String,
    pub label: String,
    pub kind: FieldKind,
    pub required: bool,
    pub help: String,
    pub default: String,
    /// (value, label). A value is usually text; it may be any JSON, and the body can then
    /// pick one member of it (`{"$field": name, "key": member}`).
    pub options: Vec<(Value, String)>,
    pub must_equal: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActionSpec {
    pub label: String,
    pub style: String,
    pub method: String,
    pub path: String,
    pub body: Value,
    pub fields: Vec<FieldSpec>,
    pub confirm: String,
    pub success: String,
    pub show: Vec<String>,
    pub prefill: Option<Prefill>,
    /// Questions put to the operator after they press send and before anything is sent.
    pub ask: Vec<Ask>,
    /// Questions put after the daemon answered in a particular way; "yes" sends again.
    pub follow_up: Vec<FollowUp>,
    /// Send once per item, with `{item}` in the path replaced by the item.
    pub each: Option<Vec<String>>,
}

impl ActionSpec {
    /// Does the operator have to see a dialog before this is sent?
    pub fn needs_dialog(&self) -> bool {
        !self.fields.is_empty()
            || !self.confirm.is_empty()
            || self.prefill.is_some()
            || !self.ask.is_empty()
            || !self.follow_up.is_empty()
            || self.each.is_some()
    }
}

/// When a question is asked. A field is named `name`, or `name.KEY` for one entry of a
/// `map` field.
#[derive(Debug, Clone, PartialEq)]
pub enum When {
    Always,
    /// The field's value differs from what it was when the dialog opened.
    Changed(String),
    /// The field was left empty.
    Empty(String),
    /// The field's value is one of these.
    OneOf { field: String, values: Vec<String> },
    /// A condition this app does not know: the action is refused, not sent unasked.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub when: When,
    pub text: String,
}

/// "If the daemon answers `status` and its answer has `has`, ask `text`; on yes, send the
/// same request again with `resend` added to the body."
#[derive(Debug, Clone, PartialEq)]
pub struct FollowUp {
    pub status: u16,
    pub has: String,
    pub text: String,
    pub resend: Value,
}

fn parse_when(v: Option<&Value>) -> When {
    let Some(m) = v.and_then(Value::as_object).filter(|m| !m.is_empty()) else {
        return When::Always;
    };
    if let Some(field) = m.get("changed").and_then(Value::as_str) {
        return When::Changed(field.to_string());
    }
    if let Some(field) = m.get("empty").and_then(Value::as_str) {
        return When::Empty(field.to_string());
    }
    if let Some(field) = m.get("field").and_then(Value::as_str) {
        if let Some(values) = m.get("one_of").and_then(Value::as_array) {
            return When::OneOf { field: field.to_string(), values: values.iter().map(value_text).collect() };
        }
    }
    When::Unknown(Value::Object(m.clone()).to_string())
}

fn parse_ask(v: &Value) -> Vec<Ask> {
    arr(v, "ask").iter().map(|a| Ask { when: parse_when(a.get("when")), text: s(a, "text") }).collect()
}

fn parse_follow_up(v: &Value) -> Vec<FollowUp> {
    arr(v, "follow_up")
        .iter()
        .map(|f| FollowUp {
            status: f.get("status").and_then(Value::as_u64).unwrap_or(0) as u16,
            has: s(f, "has"),
            text: s(f, "text"),
            resend: f.get("resend").cloned().unwrap_or(Value::Null),
        })
        .collect()
}

/// Field values by name, as they go into a body.
pub type Values = HashMap<String, Value>;

/// The values of every field, without refusing anything: a field that does not pass its
/// checks counts as empty. For "what it was" and for wording questions, not for sending.
pub fn lenient_values(action: &ActionSpec, inputs: &[FieldInput]) -> Values {
    action
        .fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let input = inputs.get(i).cloned().unwrap_or_else(|| initial_input(f));
            (f.name.clone(), field_value(f, &input).unwrap_or(Value::Null))
        })
        .collect()
}

/// The text of `name` or `name.KEY` in `values`; empty when there is none.
fn lookup(values: &Values, reference: &str) -> String {
    let (name, key) = match reference.split_once('.') {
        Some((name, key)) => (name, Some(key)),
        None => (reference, None),
    };
    let value = match (values.get(name), key) {
        (Some(v), Some(key)) => v.get(key).cloned().unwrap_or(Value::Null),
        (Some(v), None) => v.clone(),
        (None, _) => Value::Null,
    };
    match value {
        Value::Null => String::new(),
        Value::Array(a) => a.iter().map(value_text).collect::<Vec<_>>().join(", "),
        other => value_text(&other),
    }
}

/// Fill a question's text. `{field:REF}` is what the operator entered, `{was:REF}` what the
/// field held when the dialog opened, `{answer:KEY}` a member of the daemon's answer; each
/// may end `|fallback`, used when the value is empty. Anything else in braces is left alone.
pub fn render_text(template: &str, now: &Values, was: &Values, answer: &Value) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let inner = &after[..close];
        let (reference, fallback) = match inner.split_once('|') {
            Some((r, f)) => (r, f),
            None => (inner, ""),
        };
        let found = if let Some(r) = reference.strip_prefix("field:") {
            Some(lookup(now, r))
        } else if let Some(r) = reference.strip_prefix("was:") {
            Some(lookup(was, r))
        } else if let Some(key) = reference.strip_prefix("answer:") {
            Some(match answer.get(key) {
                Some(Value::Null) | None => String::new(),
                Some(v) => value_text(v),
            })
        } else {
            None
        };
        match found {
            Some(text) if text.is_empty() => out.push_str(fallback),
            Some(text) => out.push_str(&text),
            None => {
                out.push('{');
                out.push_str(inner);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// One use of an action: what was entered, the questions still to put, and the body to send.
/// The window only shows what this hands it; the order of questions and sends is decided here.
#[derive(Debug, Clone, PartialEq)]
pub struct Conversation {
    now: Values,
    was: Values,
    body: Value,
    questions: Vec<String>,
    follow_ups: Vec<FollowUp>,
}

impl Conversation {
    /// Check what was entered and work out the body and the questions. `was` is what the
    /// fields held when the dialog opened (after any prefill).
    pub fn start(action: &ActionSpec, inputs: &[FieldInput], was: &[FieldInput]) -> Result<Self, String> {
        let now = collect_values(action, inputs)?;
        let body = fill_body(&action.body, &now)?;
        let was = lenient_values(action, was);
        let mut questions = Vec::new();
        for ask in &action.ask {
            let asked = match &ask.when {
                When::Always => true,
                When::Changed(field) => lookup(&now, field) != lookup(&was, field),
                When::Empty(field) => lookup(&now, field).is_empty(),
                When::OneOf { field, values } => values.contains(&lookup(&now, field)),
                When::Unknown(what) => {
                    return Err(format!(
                        "this action asks a question under a condition this app does not know ({what}); \
                         use a newer app or the web dashboard"
                    ))
                }
            };
            if asked {
                questions.push(render_text(&ask.text, &now, &was, &Value::Null));
            }
        }
        // Asked in the order described.
        questions.reverse();
        Ok(Self { now, was, body, questions, follow_ups: action.follow_up.clone() })
    }

    /// The next question to put before sending; `None` when it is time to send.
    pub fn next_question(&mut self) -> Option<String> {
        self.questions.pop()
    }

    pub fn body(&self) -> &Value {
        &self.body
    }

    /// The daemon answered. If the description has a follow-up for this answer, the body is
    /// changed for the resend and the question to put first is returned. Each follow-up is
    /// used at most once, so a daemon that keeps refusing cannot loop the operator.
    pub fn after_answer(&mut self, status: u16, answer: &Value) -> Option<String> {
        let truthy = |v: Option<&Value>| match v {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::Number(n)) => n.as_f64() != Some(0.0),
            Some(Value::String(text)) => !text.is_empty(),
            Some(_) => true,
        };
        let index = self.follow_ups.iter().position(|f| f.status == status && truthy(answer.get(&f.has)))?;
        let follow = self.follow_ups.remove(index);
        if let (Value::Object(body), Value::Object(more)) = (&mut self.body, &follow.resend) {
            for (k, v) in more {
                body.insert(k.clone(), v.clone());
            }
        }
        Some(render_text(&follow.text, &self.now, &self.was, answer))
    }
}

/// The path for one item of an `each` action: `{item}` replaced, percent-encoded. The
/// finished path is checked like any other: every path the app sends passes the same rule,
/// and an item such as `..` must not make one that the rule would have refused.
pub fn each_path(path: &str, item: &str) -> Result<String, String> {
    let full = path.replace("{item}", &encode(item));
    if item.is_empty() || !allowed_path(&full) {
        return Err(format!("not sent: the daemon described a path outside its operator routes ({full})"));
    }
    Ok(full)
}

/// What to tell the operator after an `each` action: how many were done, and for each one
/// that was not, the daemon's own words.
pub fn each_outcome(action: &ActionSpec, total: usize, refused: &[String]) -> Outcome {
    let done = total - refused.len();
    let mut text = format!("{}: {done} of {total} done.", action.label);
    if !refused.is_empty() {
        text.push_str("\nNot done:\n");
        text.push_str(&refused.join("\n"));
    }
    Outcome { tone: if refused.is_empty() { "ok" } else { "warn" }, text, settled: true }
}

fn parse_field(v: &Value) -> FieldSpec {
    let kind = match s(v, "type").as_str() {
        "text" | "" => FieldKind::Text,
        "secret" => FieldKind::Secret,
        "number" => FieldKind::Number,
        "bool" => FieldKind::Bool,
        "select" => FieldKind::Select,
        "list" => FieldKind::List,
        "map" => FieldKind::Map,
        other => FieldKind::Unknown(other.to_string()),
    };
    FieldSpec {
        name: s(v, "name"),
        label: match s(v, "label") {
            l if l.is_empty() => s(v, "name"),
            l => l,
        },
        kind,
        required: v.get("required").and_then(Value::as_bool).unwrap_or(false),
        help: s(v, "help"),
        default: s(v, "default"),
        options: arr(v, "options")
            .iter()
            .map(|o| {
                let value = o.get("value").cloned().unwrap_or(Value::Null);
                let label = match s(o, "label") {
                    l if l.is_empty() => value_text(&value),
                    l => l,
                };
                (value, label)
            })
            .collect(),
        must_equal: s(v, "must_equal"),
    }
}

fn parse_prefill(v: &Value) -> Option<Prefill> {
    let p = v.get("prefill").filter(|p| p.is_object())?;
    Some(Prefill {
        path: s(p, "path"),
        fields: p
            .get("fields")
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(name, pointer)| (name.clone(), value_text(pointer))).collect())
            .unwrap_or_default(),
    })
}

pub fn parse_action(v: &Value) -> ActionSpec {
    ActionSpec {
        label: match s(v, "label") {
            l if l.is_empty() => "Do it".to_string(),
            l => l,
        },
        style: s(v, "style"),
        method: s(v, "method").to_ascii_uppercase(),
        path: s(v, "path"),
        body: v.get("body").cloned().unwrap_or(Value::Null),
        fields: arr(v, "fields").iter().map(parse_field).collect(),
        confirm: s(v, "confirm"),
        success: s(v, "success"),
        show: arr(v, "show").iter().filter_map(Value::as_str).map(str::to_string).collect(),
        prefill: parse_prefill(v),
        ask: parse_ask(v),
        follow_up: parse_follow_up(v),
        each: v
            .get("each")
            .and_then(|e| e.get("items"))
            .and_then(Value::as_array)
            .map(|items| items.iter().map(value_text).collect()),
    }
}

/// What the operator entered for one field.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldInput {
    Text(String),
    Bool(bool),
    /// Index into the field's options.
    Choice(usize),
}

/// The starting input for a field: its default, or empty.
pub fn initial_input(f: &FieldSpec) -> FieldInput {
    match f.kind {
        FieldKind::Bool => FieldInput::Bool(f.default == "true"),
        FieldKind::Select => FieldInput::Choice(
            f.options
                .iter()
                .position(|(value, _)| value.as_str() == Some(f.default.as_str()))
                .unwrap_or(0),
        ),
        _ => FieldInput::Text(f.default.clone()),
    }
}

/// Check one input against its field and turn it into the JSON value the body gets.
/// An empty optional input becomes `null` (or an empty list), as the web dashboard sends it.
pub fn field_value(f: &FieldSpec, input: &FieldInput) -> Result<Value, String> {
    let missing = || format!("\"{}\" is required", f.label);
    match (&f.kind, input) {
        (FieldKind::Unknown(kind), _) => Err(format!(
            "this action needs an input of type \"{kind}\", which this app cannot draw; \
             use a newer app or the web dashboard"
        )),
        (FieldKind::Bool, FieldInput::Bool(b)) => Ok(Value::Bool(*b)),
        (FieldKind::Select, FieldInput::Choice(i)) => match f.options.get(*i) {
            Some((value, _)) => Ok(value.clone()),
            None if f.required => Err(missing()),
            None => Ok(Value::Null),
        },
        (kind, FieldInput::Text(raw)) => {
            // A secret is sent exactly as typed; everything else is trimmed.
            let typed = if *kind == FieldKind::Secret { raw.as_str() } else { raw.trim() };
            if !f.must_equal.is_empty() && typed != f.must_equal {
                return Err(format!("\"{}\" must be exactly: {}", f.label, f.must_equal));
            }
            if typed.is_empty() {
                if f.required {
                    return Err(missing());
                }
                return Ok(match kind {
                    FieldKind::List => Value::Array(vec![]),
                    FieldKind::Map => Value::Object(serde_json::Map::new()),
                    _ => Value::Null,
                });
            }
            match kind {
                FieldKind::Map => {
                    let mut out = serde_json::Map::new();
                    for line in typed.lines().map(str::trim).filter(|l| !l.is_empty()) {
                        let Some((key, value)) = line.split_once('=') else {
                            return Err(format!("\"{}\": each line must be KEY=VALUE, and this one is not: {line}", f.label));
                        };
                        let key = key.trim();
                        if key.is_empty() {
                            return Err(format!("\"{}\": a line has no key before the = sign: {line}", f.label));
                        }
                        out.insert(key.to_string(), Value::String(value.trim().to_string()));
                    }
                    Ok(Value::Object(out))
                }
                FieldKind::Number => {
                    if let Ok(n) = typed.parse::<i64>() {
                        Ok(Value::from(n))
                    } else if let Ok(x) = typed.parse::<f64>() {
                        serde_json::Number::from_f64(x)
                            .map(Value::Number)
                            .ok_or_else(|| format!("\"{}\" must be a number", f.label))
                    } else {
                        Err(format!("\"{}\" must be a number", f.label))
                    }
                }
                FieldKind::List => Ok(Value::Array(
                    typed
                        .split(',')
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(|x| Value::String(x.to_string()))
                        .collect(),
                )),
                _ => Ok(Value::String(typed.to_string())),
            }
        }
        _ => Err(format!("\"{}\" has an input this app did not expect", f.label)),
    }
}

/// Check every input and collect the values by field name.
pub fn collect_values(
    action: &ActionSpec,
    inputs: &[FieldInput],
) -> Result<HashMap<String, Value>, String> {
    let mut out = HashMap::new();
    for (i, f) in action.fields.iter().enumerate() {
        let input = inputs.get(i).cloned().unwrap_or_else(|| initial_input(f));
        out.insert(f.name.clone(), field_value(f, &input)?);
    }
    Ok(out)
}

/// The body to send: the description's body with each `{"$field": "<name>"}` replaced by the
/// value entered for that field. A placeholder naming a field the action never declared is an
/// error, so a malformed description cannot send a half-filled request.
pub fn fill_body(body: &Value, values: &HashMap<String, Value>) -> Result<Value, String> {
    fill(body, values, 0)
}

fn fill(body: &Value, values: &HashMap<String, Value>, depth: u8) -> Result<Value, String> {
    match body {
        Value::Object(m) if m.contains_key("$field") => {
            let name = m["$field"].as_str().unwrap_or_default();
            let mut value = values
                .get(name)
                .cloned()
                .ok_or_else(|| format!("the daemon described an input \"{name}\" it did not declare"))?;
            // `key`: one member of the object a select chose.
            if let Some(key) = m.get("key").and_then(Value::as_str) {
                value = value.get(key).cloned().unwrap_or(Value::Null);
            }
            // `nested`: the value a select chose is itself a piece of body with placeholders
            // (the choice decides the shape, another field supplies the content).
            if m.get("nested").and_then(Value::as_bool).unwrap_or(false) {
                if depth >= 3 {
                    return Err(format!("the daemon described inputs that refer to each other (\"{name}\")"));
                }
                value = fill(&value, values, depth + 1)?;
            }
            // `as`: the typed text in another form. Only "slug" exists.
            match m.get("as").and_then(Value::as_str) {
                None => {}
                Some("slug") => value = Value::String(slug(&value_text(&value))),
                Some(other) => {
                    return Err(format!(
                        "the daemon asked for \"{name}\" as \"{other}\", which this app cannot do; \
                         use a newer app or the web dashboard"
                    ))
                }
            }
            let prefixed = match (m.get("prefix").and_then(Value::as_str), &value) {
                (Some(prefix), Value::String(text)) => Some(format!("{prefix}{text}")),
                _ => None,
            };
            if let Some(text) = prefixed {
                value = Value::String(text);
            }
            // `or`: what to send when the input was left empty, instead of null.
            if value.is_null() {
                if let Some(otherwise) = m.get("or") {
                    value = otherwise.clone();
                }
            }
            Ok(value)
        }
        Value::Object(m) => {
            let mut out = serde_json::Map::new();
            for (k, v) in m {
                out.insert(k.clone(), fill(v, values, depth)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(a) => a.iter().map(|v| fill(v, values, depth)).collect::<Result<Vec<_>, _>>().map(Value::Array),
        other => Ok(other.clone()),
    }
}

/// Lowercase, with every run of other characters as one dash, and no dash at either end:
/// "No curl, please" becomes "no-curl-please". The dashboard derives rule ids the same way.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

fn allowed_path(path: &str) -> bool {
    path.starts_with("/api/") && !path.contains("://") && !path.contains("..")
}

/// May this app send this request? Only the daemon's own operator routes, by the four
/// methods the vocabulary names. A description cannot point the app anywhere else.
pub fn check_request(action: &ActionSpec) -> Result<(), String> {
    if !["GET", "POST", "PUT", "DELETE"].contains(&action.method.as_str()) {
        return Err(format!("the daemon described a request method this app does not send: {}", action.method));
    }
    if !allowed_path(&action.path) {
        return Err(format!("the daemon described a path outside its operator routes: {}", action.path));
    }
    if let Some(prefill) = &action.prefill {
        if !allowed_path(&prefill.path) {
            return Err(format!("the daemon described a path outside its operator routes: {}", prefill.path));
        }
    }
    Ok(())
}

/// The editor's starting inputs, from the answer of the action's `prefill` route. A field
/// the answer has nothing for keeps its default.
pub fn prefilled_inputs(action: &ActionSpec, answer: &Value) -> Vec<FieldInput> {
    let pointers: HashMap<&str, &str> = action
        .prefill
        .iter()
        .flat_map(|p| p.fields.iter().map(|(name, pointer)| (name.as_str(), pointer.as_str())))
        .collect();
    action
        .fields
        .iter()
        .map(|f| {
            let found = pointers.get(f.name.as_str()).and_then(|p| answer.pointer(p)).filter(|v| !v.is_null());
            match (found, &f.kind) {
                (None, _) => initial_input(f),
                (Some(v), FieldKind::Bool) => FieldInput::Bool(v.as_bool().unwrap_or(false)),
                (Some(v), FieldKind::Select) => {
                    FieldInput::Choice(f.options.iter().position(|(value, _)| value == v).unwrap_or(0))
                }
                (Some(Value::Object(m)), FieldKind::Map) => FieldInput::Text(
                    m.iter().map(|(k, v)| format!("{k}={}", value_text(v))).collect::<Vec<_>>().join("\n"),
                ),
                (Some(Value::Array(a)), FieldKind::List) => {
                    FieldInput::Text(a.iter().map(value_text).collect::<Vec<_>>().join(", "))
                }
                (Some(v), _) => FieldInput::Text(value_text(v)),
            }
        })
        .collect()
}

/// What to tell the operator after the daemon answered an action.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// ok | warn | bad
    pub tone: &'static str,
    pub text: String,
    /// Did the act happen (or was it already settled)? Then the dialog can close.
    pub settled: bool,
}

pub fn outcome(action: &ActionSpec, status: u16, body: &Value) -> Outcome {
    let said = s(body, "error");
    match status {
        // 202: the daemon recorded the request but needs more operator signatures first.
        202 => Outcome {
            tone: "warn",
            text: format!(
                "{}: not done yet. {} (have {}, need {})",
                action.label,
                match s(body, "escalate") {
                    e if e.is_empty() => "The daemon needs more operator signatures.".to_string(),
                    e => e,
                },
                s(body, "have"),
                s(body, "need"),
            ),
            settled: true,
        },
        200..=299 => {
            let mut text = if action.success.is_empty() {
                format!("{}: done.", action.label)
            } else {
                action.success.clone()
            };
            for key in &action.show {
                let v = s(body, key);
                if !v.is_empty() {
                    text.push_str(&format!(" {key}: {v}"));
                }
            }
            Outcome { tone: "ok", text, settled: true }
        }
        // 409: the daemon says the world moved. Often another view already did this, so it is
        // reported as that, not as a failure of the operator's click.
        409 => Outcome {
            tone: "warn",
            text: format!(
                "{}: already settled or changed elsewhere. {}",
                action.label,
                if said.is_empty() { "The screen has been re-read.".to_string() } else { said }
            ),
            settled: true,
        },
        _ => Outcome {
            tone: "bad",
            text: format!(
                "{}: refused. {}",
                action.label,
                if said.is_empty() { format!("The daemon answered {status}.") } else { said }
            ),
            settled: false,
        },
    }
}

// ---------------------------------------------------------------------------------------
// Screens
// ---------------------------------------------------------------------------------------

/// What a button does.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Send an action (after its dialog, if it has one).
    Action(ActionSpec),
    /// Re-read the screen with a filter set. A `shared` filter is kept for every screen
    /// (the member filter: a member picked on one screen is the member on all).
    Param { name: String, value: String, shared: bool },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Button {
    pub label: String,
    /// primary | normal | danger | selected
    pub style: String,
    /// Index into [`View::ops`].
    pub op: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stat {
    pub label: String,
    pub value: String,
    pub tone: String,
}

/// One drawable line. A screen is a flat list of these, so a long screen scrolls as one list
/// and only the visible lines cost anything.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Line {
    /// heading | title | paragraph | notice | kv | stats | choices | thead | trow | empty |
    /// form | buttons
    pub kind: &'static str,
    pub text: String,
    pub sub: String,
    /// "" | ok | warn | bad | dim | info
    pub tone: String,
    pub cells: Vec<String>,
    /// One per cell, summing to 1.
    pub weights: Vec<f32>,
    pub buttons: Vec<Button>,
    pub stats: Vec<Stat>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct View {
    pub id: String,
    pub title: String,
    pub refresh_secs: u64,
    pub lines: Vec<Line>,
    pub ops: Vec<Op>,
}

fn line(kind: &'static str, text: impl Into<String>) -> Line {
    Line { kind, text: text.into(), ..Line::default() }
}

fn notice_line(tone: &str, text: impl Into<String>) -> Line {
    Line { tone: tone.to_string(), ..line("notice", text) }
}

fn severity_tone(severity: &str) -> &'static str {
    match severity {
        "success" => "ok",
        "warning" => "warn",
        "error" => "bad",
        _ => "info",
    }
}

fn button(ops: &mut Vec<Op>, action: &Value) -> Button {
    let spec = parse_action(action);
    let b = Button {
        label: spec.label.clone(),
        style: match spec.style.as_str() {
            "primary" => "primary".to_string(),
            "danger" => "danger".to_string(),
            _ => "normal".to_string(),
        },
        op: ops.len(),
    };
    ops.push(Op::Action(spec));
    b
}

fn weights(columns: &[Value]) -> Vec<f32> {
    let raw: Vec<f32> = columns
        .iter()
        .map(|c| c.get("weight").and_then(Value::as_f64).filter(|w| *w > 0.0).unwrap_or(1.0) as f32)
        .collect();
    let total: f32 = raw.iter().sum();
    raw.iter().map(|w| w / total).collect()
}

/// Flatten a screen description into lines and the operations its buttons perform.
pub fn build_view(screen: &Value) -> View {
    let mut view = View {
        id: s(screen, "id"),
        title: s(screen, "title"),
        refresh_secs: screen.get("refresh_secs").and_then(Value::as_u64).unwrap_or(15).max(2),
        ..View::default()
    };
    let described = screen.get("vocabulary").and_then(Value::as_u64).unwrap_or(0);
    if described > u64::from(VOCABULARY) {
        view.lines.push(notice_line(
            "warn",
            format!(
                "This daemon describes screens in a newer format (version {described}) than this \
                 app draws (version {VOCABULARY}). Parts it cannot draw are marked below. Update \
                 the app to see everything."
            ),
        ));
    }
    for block in arr(screen, "blocks") {
        add_block(&mut view, block);
    }
    view
}

fn add_block(view: &mut View, b: &Value) {
    let kind = s(b, "kind");
    match kind.as_str() {
        "heading" => view.lines.push(line("heading", s(b, "text"))),
        "paragraph" => view.lines.push(line("paragraph", s(b, "text"))),
        "notice" => view.lines.push(notice_line(severity_tone(&s(b, "severity")), s(b, "text"))),
        "key_values" => {
            let title = s(b, "title");
            if !title.is_empty() {
                view.lines.push(line("title", title));
            }
            for item in arr(b, "items") {
                view.lines.push(Line { sub: s(item, "value"), ..line("kv", s(item, "key")) });
            }
        }
        "stats" => {
            let stats = arr(b, "items")
                .iter()
                .map(|i| Stat { label: s(i, "label"), value: s(i, "value"), tone: s(i, "tone") })
                .collect();
            view.lines.push(Line { stats, ..line("stats", "") });
        }
        "choices" => {
            let param = s(b, "param");
            let current = s(b, "current");
            let shared = b.get("shared").and_then(Value::as_bool).unwrap_or(false);
            let buttons = arr(b, "options")
                .iter()
                .map(|o| {
                    let value = s(o, "value");
                    let btn = Button {
                        label: match s(o, "label") {
                            l if l.is_empty() => value.clone(),
                            l => l,
                        },
                        style: if value == current { "selected".into() } else { "normal".into() },
                        op: view.ops.len(),
                    };
                    view.ops.push(Op::Param { name: param.clone(), value, shared });
                    btn
                })
                .collect();
            view.lines.push(Line { buttons, ..line("choices", s(b, "label")) });
        }
        "table" => {
            let title = s(b, "title");
            if !title.is_empty() {
                view.lines.push(line("title", title));
            }
            let columns = arr(b, "columns");
            let w = weights(columns);
            let rows = arr(b, "rows");
            if rows.is_empty() {
                let empty = s(b, "empty");
                view.lines.push(line("empty", if empty.is_empty() { "Nothing here.".to_string() } else { empty }));
            } else {
                view.lines.push(Line {
                    cells: columns.iter().map(|c| s(c, "title")).collect(),
                    weights: w.clone(),
                    ..line("thead", "")
                });
                for r in rows {
                    let mut cells: Vec<String> = arr(r, "cells").iter().map(value_text).collect();
                    // A row narrower or wider than the header still lines up with it.
                    cells.resize(columns.len(), String::new());
                    let buttons = arr(r, "actions").iter().map(|a| button(&mut view.ops, a)).collect();
                    view.lines.push(Line {
                        cells,
                        weights: w.clone(),
                        sub: s(r, "detail"),
                        tone: s(r, "tone"),
                        buttons,
                        ..line("trow", "")
                    });
                }
            }
            let truncated = s(b, "truncated");
            if !truncated.is_empty() {
                view.lines.push(line("empty", truncated));
            }
        }
        "form" => {
            let buttons = match b.get("action") {
                Some(a) => vec![button(&mut view.ops, a)],
                None => vec![],
            };
            view.lines.push(Line { sub: s(b, "help"), buttons, ..line("form", s(b, "title")) });
        }
        "actions" => {
            let buttons = arr(b, "actions").iter().map(|a| button(&mut view.ops, a)).collect();
            view.lines.push(Line { buttons, ..line("buttons", "") });
        }
        other => view.lines.push(notice_line(
            "warn",
            format!(
                "This app cannot draw a part of this screen (a block of kind \"{other}\"). \
                 Update the app, or open the web dashboard to see it."
            ),
        )),
    }
}

/// The request path for a screen with its filters, percent-encoded.
pub fn screen_path(id: &str, params: &HashMap<String, String>) -> String {
    let mut path = format!("/api/screens/{}", encode(id));
    let mut names: Vec<&String> = params.keys().collect();
    names.sort();
    for (i, name) in names.into_iter().enumerate() {
        path.push(if i == 0 { '?' } else { '&' });
        path.push_str(&encode(name));
        path.push('=');
        path.push_str(&encode(&params[name]));
    }
    path
}

fn encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn action(v: Value) -> ActionSpec {
        parse_action(&v)
    }

    #[test]
    fn the_manifest_is_ordered_and_keeps_attention() {
        let m = parse_manifest(&json!({
            "vocabulary": 1,
            "screens": [
                {"id": "govern.vault", "title": "Vault", "group": "Govern", "order": 90},
                {"id": "agents", "title": "Agents", "group": "", "order": 10},
                {"id": "", "title": "nameless"},
            ],
            "attention": [{"severity": "warning", "text": "2 waiting", "screen": "govern.ledger",
                           "params": {"status": "open"}}],
        }));
        assert_eq!(m.screens.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["agents", "govern.vault"]);
        assert_eq!(m.attention[0].params["status"], "open");
    }

    #[test]
    fn typed_values_go_where_the_description_says_and_nowhere_else() {
        let a = action(json!({
            "label": "Approve", "method": "post", "path": "/api/operator/gate-escalation",
            "body": {"id": "esc-1", "approve": true, "reason": {"$field": "reason"},
                     "nested": [{"$field": "reason"}, "kept"]},
            "fields": [{"name": "reason", "label": "Reason", "type": "text", "required": true}],
        }));
        assert_eq!(a.method, "POST");
        let values = collect_values(&a, &[FieldInput::Text("  looks right ".into())]).unwrap();
        assert_eq!(
            fill_body(&a.body, &values).unwrap(),
            json!({"id": "esc-1", "approve": true, "reason": "looks right", "nested": ["looks right", "kept"]})
        );
    }

    #[test]
    fn a_required_reason_left_empty_is_refused_before_anything_is_sent() {
        let a = action(json!({
            "label": "Approve", "method": "POST", "path": "/api/x", "body": {"reason": {"$field": "reason"}},
            "fields": [{"name": "reason", "label": "Reason", "type": "text", "required": true}],
        }));
        let err = collect_values(&a, &[FieldInput::Text("   ".into())]).unwrap_err();
        assert!(err.contains("Reason") && err.contains("required"), "{err}");
        // With no input at all the default (empty) applies, and it is refused the same way.
        assert!(collect_values(&a, &[]).is_err());
    }

    #[test]
    fn an_optional_field_left_empty_is_sent_as_null_and_an_empty_list_as_a_list() {
        let a = action(json!({
            "label": "Add", "method": "POST", "path": "/api/vault",
            "body": {"reason": {"$field": "reason"}, "tags": {"$field": "tags"}, "who": {"$field": "who"}},
            "fields": [
                {"name": "reason", "type": "text", "required": false},
                {"name": "tags", "type": "list", "required": false},
                {"name": "who", "type": "list", "required": false},
            ],
        }));
        let values = collect_values(
            &a,
            &[FieldInput::Text("".into()), FieldInput::Text("".into()), FieldInput::Text("codex, kimi ,,".into())],
        )
        .unwrap();
        assert_eq!(fill_body(&a.body, &values).unwrap(), json!({"reason": null, "tags": [], "who": ["codex", "kimi"]}));
    }

    #[test]
    fn numbers_booleans_and_choices_keep_their_types() {
        let a = action(json!({
            "label": "Grant", "method": "POST", "path": "/api/scope/grant",
            "body": {"n": {"$field": "n"}, "deep": {"$field": "deep"}, "preset": {"$field": "preset"}},
            "fields": [
                {"name": "n", "type": "number", "required": true},
                {"name": "deep", "type": "bool", "default": "true"},
                {"name": "preset", "type": "select", "default": "strict",
                 "options": [{"value": "safety", "label": "Safety"}, {"value": "strict", "label": "Strict"}]},
            ],
        }));
        let defaults: Vec<FieldInput> = a.fields.iter().map(initial_input).collect();
        assert_eq!(defaults[1], FieldInput::Bool(true));
        assert_eq!(defaults[2], FieldInput::Choice(1), "the default option is preselected");
        let values = collect_values(&a, &[FieldInput::Text("3600".into()), defaults[1].clone(), defaults[2].clone()]).unwrap();
        assert_eq!(fill_body(&a.body, &values).unwrap(), json!({"n": 3600, "deep": true, "preset": "strict"}));
        assert!(collect_values(&a, &[FieldInput::Text("soon".into())]).unwrap_err().contains("number"));
    }

    #[test]
    fn type_the_name_to_confirm_must_match_exactly() {
        let a = action(json!({
            "label": "Delete", "method": "DELETE", "path": "/api/vault/github-pat", "body": null,
            "fields": [{"name": "confirm_name", "label": "Type the name", "type": "text",
                        "required": true, "must_equal": "github-pat"}],
        }));
        assert!(collect_values(&a, &[FieldInput::Text("github".into())]).is_err());
        assert!(collect_values(&a, &[FieldInput::Text("github-pat".into())]).is_ok());
        assert_eq!(fill_body(&a.body, &HashMap::new()).unwrap(), Value::Null);
    }

    #[test]
    fn an_input_type_this_app_does_not_know_refuses_the_action() {
        let a = action(json!({
            "label": "Pick", "method": "POST", "path": "/api/x", "body": {},
            "fields": [{"name": "when", "type": "date"}],
        }));
        let err = collect_values(&a, &[FieldInput::Text("2026-12-09".into())]).unwrap_err();
        assert!(err.contains("date") && err.contains("cannot draw"), "{err}");
    }

    #[test]
    fn a_placeholder_for_an_undeclared_field_is_an_error_not_a_hole() {
        let err = fill_body(&json!({"reason": {"$field": "reason"}}), &HashMap::new()).unwrap_err();
        assert!(err.contains("reason"), "{err}");
    }

    #[test]
    fn only_the_daemons_operator_routes_can_be_called() {
        let ok = action(json!({"label": "x", "method": "PUT", "path": "/api/policy/preset"}));
        assert!(check_request(&ok).is_ok());
        for (method, path) in [
            ("POST", "https://elsewhere.example/api/x"),
            ("POST", "/mcp"),
            ("POST", "/api/../callback"),
            ("PATCH", "/api/x"),
        ] {
            let bad = action(json!({"label": "x", "method": method, "path": path}));
            assert!(check_request(&bad).is_err(), "{method} {path}");
        }
    }

    #[test]
    fn outcomes_tell_done_from_settled_elsewhere_from_refused() {
        let a = action(json!({"label": "Approve", "method": "POST", "path": "/api/x", "show": ["witnessEntryHash"]}));
        let done = outcome(&a, 200, &json!({"witnessEntryHash": "abc123"}));
        assert_eq!((done.tone, done.settled), ("ok", true));
        assert!(done.text.contains("abc123"));
        let conflict = outcome(&a, 409, &json!({"error": "already decided"}));
        assert_eq!((conflict.tone, conflict.settled), ("warn", true));
        assert!(conflict.text.contains("already decided"));
        let quorum = outcome(&a, 202, &json!({"escalate": "needs a quorum", "have": 1, "need": 2}));
        assert!(quorum.text.contains("have 1, need 2"), "{}", quorum.text);
        let refused = outcome(&a, 400, &json!({"error": "reason required"}));
        assert_eq!((refused.tone, refused.settled), ("bad", false));
        assert!(outcome(&a, 500, &Value::Null).text.contains("500"));
    }

    fn sample_screen() -> Value {
        json!({
            "vocabulary": 1, "id": "govern.vault", "title": "Vault", "refresh_secs": 10,
            "blocks": [
                {"kind": "heading", "text": "Vault"},
                {"kind": "notice", "severity": "warning", "text": "careful"},
                {"kind": "key_values", "title": "Facts", "items": [{"key": "a", "value": "1"}]},
                {"kind": "stats", "items": [{"label": "Entries", "value": "2", "tone": ""}]},
                {"kind": "choices", "param": "status", "label": "Status", "current": "open",
                 "options": [{"value": "all", "label": "all (3)"}, {"value": "open", "label": "open (1)"}]},
                {"kind": "table", "title": "Entries", "empty": "none",
                 "columns": [{"title": "Name", "weight": 3}, {"title": "Who", "weight": 1}],
                 "rows": [{"cells": ["github-pat", "anyone"], "tone": "warn", "detail": "exposed",
                           "actions": [{"label": "Delete", "style": "danger", "method": "DELETE",
                                        "path": "/api/vault/github-pat", "body": null,
                                        "fields": [], "confirm": "Delete?"}]}]},
                {"kind": "table", "title": "Empty one", "empty": "none", "columns": [{"title": "A"}], "rows": []},
                {"kind": "form", "title": "Add", "help": "adds one",
                 "action": {"label": "Add", "method": "POST", "path": "/api/vault", "body": {}}},
                {"kind": "actions", "actions": [{"label": "Ratify all", "method": "POST", "path": "/api/gates/ratify"}]},
            ],
        })
    }

    #[test]
    fn every_block_kind_becomes_lines_and_every_button_an_operation() {
        let v = build_view(&sample_screen());
        let kinds: Vec<&str> = v.lines.iter().map(|l| l.kind).collect();
        assert_eq!(
            kinds,
            ["heading", "notice", "title", "kv", "stats", "choices", "title", "thead", "trow",
             "title", "empty", "form", "buttons"]
        );
        assert_eq!(v.refresh_secs, 10);
        // The two filter options, the row's Delete, the form's Add, the Ratify all button.
        assert_eq!(v.ops.len(), 5);
        let choices = &v.lines[5];
        assert_eq!(choices.buttons[1].style, "selected");
        assert_eq!(v.ops[choices.buttons[0].op], Op::Param { name: "status".into(), value: "all".into(), shared: false });
        let row = &v.lines[8];
        assert_eq!(row.cells, ["github-pat", "anyone"]);
        assert_eq!(row.weights, [0.75f32, 0.25f32]);
        assert_eq!((row.tone.as_str(), row.sub.as_str()), ("warn", "exposed"));
        match &v.ops[row.buttons[0].op] {
            Op::Action(a) => {
                assert_eq!((a.method.as_str(), a.path.as_str()), ("DELETE", "/api/vault/github-pat"));
                assert!(a.needs_dialog(), "a confirmation text means a dialog first");
            }
            other => panic!("expected an action, got {other:?}"),
        }
        assert_eq!(v.lines[10].text, "none");
    }

    #[test]
    fn a_block_kind_this_app_does_not_know_is_shown_as_such_never_dropped() {
        let v = build_view(&json!({
            "vocabulary": VOCABULARY + 1, "id": "x", "title": "X",
            "blocks": [{"kind": "heading", "text": "X"}, {"kind": "chart", "series": []}, {"kind": "paragraph", "text": "after"}],
        }));
        let kinds: Vec<&str> = v.lines.iter().map(|l| l.kind).collect();
        assert_eq!(kinds, ["notice", "heading", "notice", "paragraph"]);
        assert!(v.lines[0].text.contains("newer format"), "{}", v.lines[0].text);
        assert!(v.lines[2].text.contains("chart") && v.lines[2].text.contains("cannot draw"));
        assert_eq!(v.lines[2].tone, "warn");
    }

    #[test]
    fn a_ragged_row_still_lines_up_with_its_header() {
        let v = build_view(&json!({"vocabulary": 1, "blocks": [{"kind": "table", "title": "",
            "columns": [{"title": "A"}, {"title": "B"}, {"title": "C"}],
            "rows": [{"cells": ["only one"]}, {"cells": ["1", "2", "3", "4"]}]}]}));
        assert!(v.lines.iter().filter(|l| l.kind == "trow").all(|l| l.cells.len() == 3 && l.weights.len() == 3));
    }

    #[test]
    fn screen_paths_carry_filters_encoded() {
        let mut p = HashMap::new();
        assert_eq!(screen_path("govern.ledger", &p), "/api/screens/govern.ledger");
        p.insert("status".to_string(), "open".to_string());
        p.insert("range".to_string(), "last week".to_string());
        assert_eq!(screen_path("govern.ledger", &p), "/api/screens/govern.ledger?range=last%20week&status=open");
    }

    #[test]
    fn a_rule_id_is_derived_from_its_name_and_an_empty_note_is_sent_as_text() {
        assert_eq!(slug("  No curl, please!  "), "no-curl-please");
        assert_eq!(slug("ALREADY-fine_1"), "already-fine-1");
        let a = action(json!({
            "label": "Add rule", "method": "PUT", "path": "/api/policy/rule",
            "body": {"id": {"$field": "name", "as": "slug", "prefix": "custom-"}, "name": {"$field": "name"},
                     "match": {"tools": [{"$field": "value"}]}, "note": {"$field": "note", "or": ""}},
            "fields": [{"name": "name", "type": "text", "required": true},
                       {"name": "value", "type": "text", "required": true},
                       {"name": "note", "type": "text"}],
        }));
        let values = collect_values(
            &a,
            &[FieldInput::Text("No curl".into()), FieldInput::Text("Bash".into()), FieldInput::Text("".into())],
        )
        .unwrap();
        assert_eq!(
            fill_body(&a.body, &values).unwrap(),
            json!({"id": "custom-no-curl", "name": "No curl", "match": {"tools": ["Bash"]}, "note": ""})
        );
        let unknown = fill_body(&json!({"x": {"$field": "name", "as": "rot13"}}), &values).unwrap_err();
        assert!(unknown.contains("rot13") && unknown.contains("cannot do"), "{unknown}");
    }

    #[test]
    fn a_choice_can_carry_several_values_and_the_body_picks_them() {
        let a = action(json!({
            "label": "Approve", "method": "POST", "path": "/api/scope/decide",
            "body": {"recursive": {"$field": "reach", "key": "recursive"},
                     "grant_path": {"$field": "reach", "key": "grant_path"}},
            "fields": [{"name": "reach", "type": "select", "required": true, "options": [
                {"value": {"grant_path": null, "recursive": false}, "label": "exactly /w/x"},
                {"value": {"grant_path": "/w", "recursive": true}, "label": "/w/**"}]}],
        }));
        let first = collect_values(&a, &[initial_input(&a.fields[0])]).unwrap();
        assert_eq!(fill_body(&a.body, &first).unwrap(), json!({"recursive": false, "grant_path": null}));
        let second = collect_values(&a, &[FieldInput::Choice(1)]).unwrap();
        assert_eq!(fill_body(&a.body, &second).unwrap(), json!({"recursive": true, "grant_path": "/w"}));
    }

    #[test]
    fn a_map_field_is_lines_of_key_value_and_an_editor_starts_from_the_route_it_names() {
        let a = action(json!({
            "label": "Inspect and edit", "method": "PUT", "path": "/api/config/seat",
            "body": {"plugin_id": "codex", "config": {"env": {"$field": "env"}, "note": {"$field": "note", "or": ""}}},
            "fields": [{"name": "env", "type": "map"}, {"name": "note", "type": "text"}],
            "prefill": {"path": "/api/config/seat/codex", "fields": {"env": "/config/env", "note": "/config/note"}},
        }));
        assert!(a.needs_dialog() && check_request(&a).is_ok());
        let answer = json!({"member": "codex", "config": {"env": {"HESTIA_ROLE": "builder", "X": "1"}, "note": "why"}});
        let inputs = prefilled_inputs(&a, &answer);
        assert_eq!(inputs, [FieldInput::Text("HESTIA_ROLE=builder\nX=1".into()), FieldInput::Text("why".into())]);
        // Edited: one value changed, one line added, a blank line ignored.
        let edited = [FieldInput::Text("HESTIA_ROLE=builder\n\nX = 2\nY=a=b".into()), inputs[1].clone()];
        let values = collect_values(&a, &edited).unwrap();
        assert_eq!(
            fill_body(&a.body, &values).unwrap(),
            json!({"plugin_id": "codex", "config": {"env": {"HESTIA_ROLE": "builder", "X": "2", "Y": "a=b"}, "note": "why"}})
        );
        let bad = collect_values(&a, &[FieldInput::Text("no equals sign".into()), inputs[1].clone()]).unwrap_err();
        assert!(bad.contains("KEY=VALUE"), "{bad}");
        // Left empty: an empty object and an empty note, never null.
        let empty = collect_values(&a, &[FieldInput::Text("".into()), FieldInput::Text("".into())]).unwrap();
        assert_eq!(fill_body(&a.body, &empty).unwrap()["config"], json!({"env": {}, "note": ""}));
        // A prefill cannot point outside the daemon's operator routes either.
        let mut elsewhere = a.clone();
        elsewhere.prefill.as_mut().unwrap().path = "https://elsewhere.example/api/x".into();
        assert!(check_request(&elsewhere).is_err());
    }

    fn seat_edit() -> ActionSpec {
        action(json!({
            "label": "Inspect and edit", "method": "PUT", "path": "/api/config/seat",
            "body": {"plugin_id": "codex", "config": {"env": {"$field": "env"}, "note": {"$field": "note", "or": ""}}},
            "fields": [{"name": "env", "type": "map"}, {"name": "note", "type": "text"}],
            "ask": [{"when": {"changed": "env.HESTIA_ROLE"},
                     "text": "Change capacity role for codex from {was:env.HESTIA_ROLE|member} to {field:env.HESTIA_ROLE|member}?"}],
        }))
    }

    #[test]
    fn a_role_change_is_asked_about_in_the_dashboards_words_and_only_when_the_role_changes() {
        let a = seat_edit();
        let was = [FieldInput::Text("HESTIA_ROLE=builder\nX=1".into()), FieldInput::Text("why".into())];
        // Another key changed, the role did not: no question, straight to sending.
        let other = [FieldInput::Text("HESTIA_ROLE=builder\nX=2".into()), was[1].clone()];
        let mut talk = Conversation::start(&a, &other, &was).unwrap();
        assert_eq!(talk.next_question(), None);
        assert_eq!(talk.body()["config"]["env"]["X"], "2");
        // The role changed: one question, naming both roles; then it is time to send.
        let changed = [FieldInput::Text("HESTIA_ROLE=reviewer\nX=1".into()), FieldInput::Text("new duties".into())];
        let mut talk = Conversation::start(&a, &changed, &was).unwrap();
        assert_eq!(talk.next_question().as_deref(), Some("Change capacity role for codex from builder to reviewer?"));
        assert_eq!(talk.next_question(), None);
        // Removed, or set where there was none: the dashboard's word for no role is "member".
        let removed = [FieldInput::Text("X=1".into()), was[1].clone()];
        let mut talk = Conversation::start(&a, &removed, &was).unwrap();
        assert_eq!(talk.next_question().as_deref(), Some("Change capacity role for codex from builder to member?"));
        let fresh = [FieldInput::Text("".into()), FieldInput::Text("".into())];
        let mut talk = Conversation::start(&a, &changed, &fresh).unwrap();
        assert_eq!(talk.next_question().as_deref(), Some("Change capacity role for codex from member to reviewer?"));
    }

    fn retire() -> ActionSpec {
        action(json!({
            "label": "Retire", "method": "POST", "path": "/api/agents/codex/retire",
            "body": {"reason": {"$field": "reason"}, "ref": {"$field": "ref"}},
            "fields": [{"name": "reason", "type": "text", "required": true}, {"name": "ref", "type": "text", "required": true}],
            "follow_up": [
                {"status": 409, "has": "acts_recently", "resend": {"confirm_active": true},
                 "text": "\"codex\" has taken {answer:acts_recently} act(s) in the last {answer:window_hours}h. Continue?"},
                {"status": 409, "has": "unmeasurable", "resend": {"confirm_active": true},
                 "text": "hestia could not count its recent acts:\n\n{answer:error}\n\nRetire it anyway?"},
            ],
        }))
    }

    #[test]
    fn a_refusal_the_description_names_becomes_a_second_question_and_yes_sends_again() {
        let a = retire();
        assert!(a.needs_dialog());
        let inputs = [FieldInput::Text("gone".into()), FieldInput::Text("issue 7".into())];
        let mut talk = Conversation::start(&a, &inputs, &inputs).unwrap();
        assert_eq!(talk.next_question(), None, "nothing to ask before the first send");
        assert_eq!(talk.body(), &json!({"reason": "gone", "ref": "issue 7"}), "the first send does not override");
        // The daemon refuses a live member, with its count.
        let question = talk.after_answer(409, &json!({"error": "live", "acts_recently": 4, "window_hours": 24}));
        assert_eq!(question.as_deref(), Some("\"codex\" has taken 4 act(s) in the last 24h. Continue?"));
        assert_eq!(talk.body(), &json!({"reason": "gone", "ref": "issue 7", "confirm_active": true}));
        // Asked once: a second identical refusal is a refusal, not a loop.
        assert_eq!(talk.after_answer(409, &json!({"acts_recently": 4, "window_hours": 24})), None);
        // The other refusal has its own question, with the daemon's reason in full.
        let mut talk = Conversation::start(&a, &inputs, &inputs).unwrap();
        let question = talk.after_answer(409, &json!({"error": "chain unreadable", "acts_recently": null, "unmeasurable": true}));
        assert!(question.unwrap().contains("chain unreadable"));
        // Any other refusal, or a 409 without the named member, asks nothing.
        let mut talk = Conversation::start(&a, &inputs, &inputs).unwrap();
        assert_eq!(talk.after_answer(409, &json!({"error": "already retired"})), None);
        assert_eq!(talk.after_answer(400, &json!({"acts_recently": 4})), None);
        assert_eq!(talk.body(), &json!({"reason": "gone", "ref": "issue 7"}), "and the body is untouched");
    }

    #[test]
    fn questions_can_depend_on_an_empty_field_or_on_a_chosen_value_and_unknown_conditions_refuse() {
        let a = action(json!({
            "label": "Add", "method": "POST", "path": "/api/vault", "body": {"name": {"$field": "name"}},
            "fields": [{"name": "name", "type": "text", "required": true}, {"name": "who", "type": "list"},
                       {"name": "preset", "type": "select", "options": [{"value": "strict"}, {"value": "permissive"}]}],
            "ask": [
                {"when": {"empty": "who"}, "text": "'{field:name}' has no allowed consumers. Add it anyway?"},
                {"when": {"field": "preset", "one_of": ["permissive"]}, "text": "Change to {field:preset}. This loosens. Continue?"},
                {"text": "Sure?"},
            ],
        }));
        let was = [FieldInput::Text("".into()), FieldInput::Text("".into()), FieldInput::Choice(0)];
        let mut talk = Conversation::start(
            &a,
            &[FieldInput::Text("pat".into()), FieldInput::Text("".into()), FieldInput::Choice(1)],
            &was,
        )
        .unwrap();
        assert_eq!(talk.next_question().as_deref(), Some("'pat' has no allowed consumers. Add it anyway?"));
        assert_eq!(talk.next_question().as_deref(), Some("Change to permissive. This loosens. Continue?"));
        assert_eq!(talk.next_question().as_deref(), Some("Sure?"));
        assert_eq!(talk.next_question(), None);
        let mut talk = Conversation::start(
            &a,
            &[FieldInput::Text("pat".into()), FieldInput::Text("codex".into()), FieldInput::Choice(0)],
            &was,
        )
        .unwrap();
        assert_eq!(talk.next_question().as_deref(), Some("Sure?"), "only the unconditional question remains");
        let odd = action(json!({"label": "x", "method": "POST", "path": "/api/x", "ask": [{"when": {"moon": "full"}, "text": "?"}]}));
        assert!(Conversation::start(&odd, &[], &[]).unwrap_err().contains("does not know"));
        // Braces that are not one of the three forms are text.
        assert_eq!(render_text("{a} {field:x|none} {answer:n}", &Values::new(), &Values::new(), &json!({"n": 3})), "{a} none 3");
    }

    #[test]
    fn a_choice_can_decide_the_shape_of_the_body_and_another_field_its_content() {
        let a = action(json!({
            "label": "Add rule", "method": "PUT", "path": "/api/policy/rule",
            "body": {"match": {"$field": "kind", "nested": true}},
            "fields": [
                {"name": "kind", "type": "select", "required": true, "options": [
                    {"value": {"categories": [{"$field": "value"}]}, "label": "a category"},
                    {"value": {"tools": [{"$field": "value"}]}, "label": "a tool"}]},
                {"name": "value", "type": "text", "required": true},
            ],
        }));
        let tool = collect_values(&a, &[FieldInput::Choice(1), FieldInput::Text("Bash".into())]).unwrap();
        assert_eq!(fill_body(&a.body, &tool).unwrap(), json!({"match": {"tools": ["Bash"]}}));
        let category = collect_values(&a, &[FieldInput::Choice(0), FieldInput::Text("network".into())]).unwrap();
        assert_eq!(fill_body(&a.body, &category).unwrap(), json!({"match": {"categories": ["network"]}}));
        // Without `nested`, what a field holds is sent as it is: typed text cannot become a placeholder.
        let plain = fill_body(&json!({"m": {"$field": "kind"}}), &tool).unwrap();
        assert_eq!(plain, json!({"m": {"tools": [{"$field": "value"}]}}));
        // A choice that refers to itself is refused, not followed forever.
        let mut loops = Values::new();
        loops.insert("kind".into(), json!({"again": {"$field": "kind", "nested": true}}));
        assert!(fill_body(&json!({"$field": "kind", "nested": true}), &loops).unwrap_err().contains("refer to each other"));
    }

    #[test]
    fn an_each_action_sends_one_request_per_item_and_reports_every_refusal() {
        let a = action(json!({
            "label": "Retire all 3 never-acted ids", "method": "POST", "path": "/api/agents/{item}/retire",
            "body": {"reason": {"$field": "reason"}}, "fields": [{"name": "reason", "type": "text", "required": true}],
            "each": {"items": ["codex-typo", "a/b", "old one"]},
        }));
        assert!(check_request(&a).is_ok());
        let items = a.each.clone().unwrap();
        let paths: Vec<String> = items.iter().map(|i| each_path(&a.path, i).unwrap()).collect();
        assert_eq!(paths, ["/api/agents/codex-typo/retire", "/api/agents/a%2Fb/retire", "/api/agents/old%20one/retire"]);
        // The finished path is checked too: an item cannot turn an allowed template into a
        // path the rule refuses.
        assert!(each_path(&a.path, "..").unwrap_err().contains("outside its operator routes"));
        assert!(each_path(&a.path, "").is_err());
        let all = each_outcome(&a, 3, &[]);
        assert_eq!((all.tone, all.text.as_str()), ("ok", "Retire all 3 never-acted ids: 3 of 3 done."));
        let some = each_outcome(&a, 3, &["a/b: this id has taken 2 act(s)".to_string()]);
        assert_eq!(some.tone, "warn");
        assert!(some.text.contains("2 of 3 done") && some.text.contains("a/b: this id has taken 2 act(s)"));
    }

    #[test]
    fn a_shared_filter_is_marked_so_the_choice_follows_the_operator_across_screens() {
        let v = build_view(&json!({"vocabulary": VOCABULARY, "blocks": [
            {"kind": "choices", "param": "member", "label": "Member", "current": "", "shared": true,
             "options": [{"value": "", "label": "all members"}, {"value": "codex", "label": "codex"}]}]}));
        assert_eq!(v.ops[1], Op::Param { name: "member".into(), value: "codex".into(), shared: true });
        assert_eq!(v.lines[0].buttons[0].style, "selected", "the empty choice is the current one");
    }
}
