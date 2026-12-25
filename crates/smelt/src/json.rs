//! The §2.1 CLI contract's `--json` surface: one JSON object per `du` /
//! `why` / `build` invocation, and the schema that pins the objects'
//! shape — `schema/cli.v1.json`, drift-checked like the protocol schema.
//!
//! §2.1, the CLI contract paragraph ("canonized from
//! `crates/smelt/src/cli.rs`, extended here"):
//!
//! > "`--json` on `du`/`why`/`build` emits one JSON object (schema in
//! >  `schema/cli.v1.json`, drift-checked like the protocol schema)."
//!
//! Three pieces live here, all dependency-free — the workspace carries no
//! JSON crate, and the worker wire, the segment formats, and the release
//! image are hand-rolled the same way:
//!
//! * the **writer** — [`JsonValue`], an ordered object (insertion order,
//!   never a hash map: INV-03's determinism rule) with a compact,
//!   byte-deterministic [`std::fmt::Display`];
//! * the **parser** — the RFC 8259 subset the contract's documents use
//!   (objects, arrays, strings, `null`/`true`/`false`, non-negative
//!   integers; no floats — none of the contract's fields carries one), so
//!   the schema file and every emitted object round-trip;
//! * the **schema** — [`Schema`], parsed from [`SCHEMA_TEXT`] (the
//!   embedded `schema/cli.v1.json`), validating an emitted object field
//!   by field: an unknown or missing field, or a wrong-typed one, is
//!   drift and fails [`Schema::validate`] — the planted-bug controls in
//!   `tests/cli_json.rs` prove the checks have teeth (§3.7).
//!
//! "Drift-checked like the protocol schema" (§2.3.1): the worker wire is
//! "versioned by a `proto_version` handshake byte; bump it on any framing
//! change". The CLI contract's schema carries the same handshake — the
//! file's `version` field and [`SCHEMA_VERSION`] must move together — and
//! [`SCHEMA_TEXT`] is `include_str!`'d from the file itself, so the
//! binary's embedded schema cannot drift from the file in the tree.
//!
//! The emitters — [`du_object`], [`why_object`], [`build_object`],
//! [`release_object`] — render the same structured facts the text
//! reports render (`DuReport::to_text`, `why`, `build`,
//! `ReleaseExport::render`), so the two surfaces can never disagree about
//! what a command answered.

use std::fmt;
use std::fmt::Write as _;
use std::path::Path;

use smelt_cas::{Group, Profile};
use smelt_driver::{BuildReport, UnitOutcome, UnitWhy, WhySummary};

use crate::clean::CleanOutcome;
use crate::doctor::DoctorReport;
use crate::du::DuReport;
use crate::gc::GcReport;
use crate::release::ReleaseExport;
use crate::repair::RepairOutcome;
use crate::stats::StatsReport;
use crate::verify::VerifyOutcome;
use crate::why::group_name;

/// The embedded `schema/cli.v1.json`: the schema the contract names, and
/// the exact bytes of the file in the tree (the include is the drift
/// check — the binary cannot carry a different schema than the repo).
pub const SCHEMA_TEXT: &str = include_str!("../../../schema/cli.v1.json");

/// The schema version this crate emits (`"version"` in
/// `schema/cli.v1.json`). The §2.3.1 handshake convention: bump this and
/// the file together, on any field-set change.
pub const SCHEMA_VERSION: u32 = 1;

/// One JSON value. Objects are ordered vectors — the field order is the
/// emitter's choice, fixed by construction, so two renders of the same
/// report are byte-identical (INV-03).
#[derive(Clone, Debug, PartialEq)]
pub enum JsonValue {
    /// `null` — an absent optional value (e.g. the release fields of a dev
    /// `build` object).
    Null,
    /// `true` / `false`.
    Bool(bool),
    /// A non-negative integer (`u64`): every byte count, generation, and
    /// file count in the contract's objects.
    Uint(u64),
    /// A string: paths render through [`Path::display`] (lossy, like the
    /// text reports), keys through their hex encoding.
    Str(String),
    /// An array of values, in order.
    Array(Vec<JsonValue>),
    /// An object: ordered `(key, value)` pairs.
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    /// Parse the RFC 8259 subset the contract's documents use: objects,
    /// arrays, strings, `null`/`true`/`false`, and non-negative integers.
    /// Floats and negative numbers are rejected — no field in
    /// `schema/cli.v1.json` carries one, so accepting one would let a
    /// drifted document parse where it must fail.
    ///
    /// # Errors
    ///
    /// Returns [`JsonError`] naming the byte offset of the first construct
    /// the subset does not admit.
    pub fn parse(text: &str) -> Result<Self, JsonError> {
        let mut parser = Parser {
            bytes: text.as_bytes(),
            pos: 0,
        };
        parser.skip_ws();
        let value = parser.value()?;
        parser.skip_ws();
        if parser.pos != parser.bytes.len() {
            return Err(parser.err("trailing bytes after the JSON document"));
        }
        Ok(value)
    }

    /// The object field named `key`, if this is an object carrying it.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(fields) => fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// The string's contents, if this is a string.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    /// The integer, if this is a `u64`.
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Uint(value) => Some(*value),
            _ => None,
        }
    }

    /// The boolean, if this is a boolean.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// The array's items, if this is an array.
    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }
}

impl fmt::Display for JsonValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => formatter.write_str("null"),
            Self::Bool(value) => write!(formatter, "{value}"),
            Self::Uint(value) => write!(formatter, "{value}"),
            Self::Str(text) => write_escaped(text, formatter),
            Self::Array(items) => {
                formatter.write_str("[")?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str(",")?;
                    }
                    write!(formatter, "{item}")?;
                }
                formatter.write_str("]")
            }
            Self::Object(fields) => {
                formatter.write_str("{")?;
                for (index, (key, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str(",")?;
                    }
                    write_escaped(key, formatter)?;
                    formatter.write_str(":")?;
                    write!(formatter, "{value}")?;
                }
                formatter.write_str("}")
            }
        }
    }
}

/// Write `text` as a JSON string literal: the two mandatory escapes, the
/// short forms for the C0 controls that name them, `\u` for the rest,
/// UTF-8 passthrough for everything else (RFC 8259 allows raw non-ASCII).
fn write_escaped(text: &str, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_str("\"")?;
    for character in text.chars() {
        match character {
            '"' => formatter.write_str("\\\"")?,
            '\\' => formatter.write_str("\\\\")?,
            '\n' => formatter.write_str("\\n")?,
            '\r' => formatter.write_str("\\r")?,
            '\t' => formatter.write_str("\\t")?,
            '\u{08}' => formatter.write_str("\\b")?,
            '\u{0c}' => formatter.write_str("\\f")?,
            control if u32::from(control) < 0x20 => {
                write!(formatter, "\\u{:04x}", u32::from(control))?;
            }
            other => formatter.write_char(other)?,
        }
    }
    formatter.write_str("\"")
}

/// A parse failure: the byte offset (1-based, matching editors) and the
/// reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
    pos: usize,
    reason: String,
}

impl fmt::Display for JsonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "byte {}: {}", self.pos + 1, self.reason)
    }
}

impl std::error::Error for JsonError {}

impl JsonError {
    /// The 1-based byte offset the parse failed at.
    #[must_use]
    pub fn pos(&self) -> usize {
        self.pos + 1
    }

    /// Why the parse failed, verbatim.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// The recursive-descent parser over the contract's JSON subset.
struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn err(&self, reason: &str) -> JsonError {
        JsonError {
            pos: self.pos,
            reason: reason.to_owned(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8, what: &str) -> Result<(), JsonError> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.err(what))
        }
    }

    fn value(&mut self) -> Result<JsonValue, JsonError> {
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(JsonValue::Str(self.string()?)),
            Some(b't') => self.literal("true", JsonValue::Bool(true)),
            Some(b'f') => self.literal("false", JsonValue::Bool(false)),
            Some(b'n') => self.literal("null", JsonValue::Null),
            Some(byte) if byte.is_ascii_digit() => self.uint(),
            Some(_) => Err(self.err("expected a JSON value")),
            None => Err(self.err("unexpected end of input")),
        }
    }

    fn literal(&mut self, word: &str, value: JsonValue) -> Result<JsonValue, JsonError> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(self.err("expected a JSON literal"))
        }
    }

    fn uint(&mut self) -> Result<JsonValue, JsonError> {
        let start = self.pos;
        while matches!(self.peek(), Some(byte) if byte.is_ascii_digit()) {
            self.pos += 1;
        }
        let digits = core::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| self.err("digits are ascii"))?;
        digits
            .parse::<u64>()
            .map(JsonValue::Uint)
            .map_err(|_| JsonError {
                pos: start,
                reason: "integer out of the u64 range".to_owned(),
            })
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.expect(b'"', "expected a string")?;
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(self.err("unterminated string")),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    self.escape(&mut out)?;
                }
                Some(byte) if byte.is_ascii() => {
                    out.push(byte as char);
                    self.pos += 1;
                }
                Some(_) => {
                    // A multi-byte UTF-8 character: consume it whole.
                    let rest =
                        core::str::from_utf8(&self.bytes[self.pos..]).map_err(|_| JsonError {
                            pos: self.pos,
                            reason: "input is utf-8".to_owned(),
                        })?;
                    let character = rest.chars().next().expect("non-empty rest");
                    out.push(character);
                    self.pos += character.len_utf8();
                }
            }
        }
    }

    fn escape(&mut self, out: &mut String) -> Result<(), JsonError> {
        let byte = self.peek().ok_or_else(|| self.err("unterminated escape"))?;
        self.pos += 1;
        match byte {
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'/' => out.push('/'),
            b'b' => out.push('\u{08}'),
            b'f' => out.push('\u{0c}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => self.unicode_escape(out)?,
            _ => return Err(self.err("unknown escape")),
        }
        Ok(())
    }

    fn unicode_escape(&mut self, out: &mut String) -> Result<(), JsonError> {
        let high = self.hex4()?;
        let character = if (0xD800..0xDC00).contains(&high) {
            // A high surrogate: the low half must follow.
            if self.bytes[self.pos..].starts_with(b"\\u") {
                self.pos += 2;
                let low = self.hex4()?;
                if !(0xDC00..0xE000).contains(&low) {
                    return Err(self.err("invalid low surrogate"));
                }
                let combined = 0x1_0000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                char::from_u32(combined).ok_or_else(|| self.err("invalid surrogate pair"))?
            } else {
                return Err(self.err("lone high surrogate"));
            }
        } else if (0xDC00..0xE000).contains(&high) {
            return Err(self.err("lone low surrogate"));
        } else {
            char::from_u32(high).ok_or_else(|| self.err("invalid \\u escape"))?
        };
        out.push(character);
        Ok(())
    }

    fn hex4(&mut self) -> Result<u32, JsonError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(self.err("truncated \\u escape"));
        }
        let digits = core::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| self.err("bad \\u digits"))?;
        let value = u32::from_str_radix(digits, 16).map_err(|_| self.err("bad \\u digits"))?;
        self.pos += 4;
        Ok(value)
    }

    fn object(&mut self) -> Result<JsonValue, JsonError> {
        self.expect(b'{', "expected an object")?;
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(fields));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':', "expected ':' after an object key")?;
            self.skip_ws();
            let value = self.value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(fields));
                }
                _ => return Err(self.err("expected ',' or '}' in an object")),
            }
        }
    }

    fn array(&mut self) -> Result<JsonValue, JsonError> {
        self.expect(b'[', "expected an array")?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            self.skip_ws();
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(self.err("expected ',' or ']' in an array")),
            }
        }
    }
}

/// A field kind the schema vocabulary admits. The contract's objects use
/// five: strings, byte/counter integers, booleans, flat string arrays
/// (digest lists), and object arrays (units, changed groups).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// A JSON string.
    Str,
    /// A JSON integer (`u64`).
    Uint,
    /// A JSON boolean.
    Bool,
    /// A JSON array whose every item is a string.
    ArrayOfStr,
    /// A JSON array whose every item is an object with exactly
    /// `0`'s field set.
    ArrayOfObj(Vec<FieldSchema>),
}

impl FieldKind {
    /// The schema vocabulary's spelling of the kind.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Str => "string",
            Self::Uint => "u64",
            Self::Bool => "bool",
            Self::ArrayOfStr => "array<string>",
            Self::ArrayOfObj(_) => "array<object>",
        }
    }

    /// The JSON value class found where this kind was expected, for the
    /// error message.
    fn found_label(value: &JsonValue) -> &'static str {
        match value {
            JsonValue::Null => "null",
            JsonValue::Bool(_) => "bool",
            JsonValue::Uint(_) => "u64",
            JsonValue::Str(_) => "string",
            JsonValue::Array(_) => "array",
            JsonValue::Object(_) => "object",
        }
    }
}

/// One field of a schema'd object: its name, its kind, and whether `null`
/// is a legal value (the release fields of a dev `build` object).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldSchema {
    /// The field's name, exactly as the emitter spells it.
    pub name: String,
    /// The kind every value of the field must have (or `null`, when
    /// [`FieldSchema::nullable`]).
    pub kind: FieldKind,
    /// Whether `null` is a legal value for the field. A nullable field is
    /// still required — the emitters always carry it, `null` where the
    /// command has nothing to report.
    pub nullable: bool,
}

/// One command's object shape: the exact field set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSchema {
    /// The command's name (`du`, `why`, `build`).
    pub name: String,
    /// The object's fields, in schema order.
    pub fields: Vec<FieldSchema>,
}

/// The `schema/cli.v1.json` document: the version handshake and the three
/// commands' field sets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    /// The schema version; must equal [`SCHEMA_VERSION`] (the test pins
    /// the two together, like the wire's `proto_version` handshake).
    pub version: u32,
    /// One shape per covered command.
    pub commands: Vec<CommandSchema>,
}

/// How validation can fail — every variant is drift the contract forbids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaError {
    /// The schema does not cover the command at all.
    UnknownCommand(String),
    /// The schema document itself is not a valid cli.v1 schema.
    MalformedSchema(String),
    /// The object carries a field the schema does not name.
    ExtraField {
        /// The object the field was found in (the command, or an array
        /// item path like `build.units[0]`).
        path: String,
        /// The field's name.
        field: String,
    },
    /// A required field is absent.
    MissingField {
        /// The object the field is missing from.
        path: String,
        /// The field's name.
        field: String,
    },
    /// A field's JSON value class disagrees with the schema's.
    WrongKind {
        /// The field's path.
        path: String,
        /// The kind the schema names.
        expected: String,
        /// The JSON value class that was found instead (`null` included).
        found: String,
    },
}

impl fmt::Display for SchemaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCommand(command) => {
                write!(formatter, "the schema does not cover `{command}`")
            }
            Self::MalformedSchema(reason) => write!(formatter, "the schema is malformed: {reason}"),
            Self::ExtraField { path, field } => {
                write!(formatter, "{path}: extra field `{field}`")
            }
            Self::MissingField { path, field } => {
                write!(formatter, "{path}: missing field `{field}`")
            }
            Self::WrongKind {
                path,
                expected,
                found,
            } => write!(formatter, "{path}: expected {expected}, found {found}"),
        }
    }
}

impl std::error::Error for SchemaError {}

impl Schema {
    /// Parse the schema document (`schema/cli.v1.json`'s text).
    ///
    /// # Errors
    ///
    /// Returns [`SchemaError::MalformedSchema`] for anything that is not a
    /// well-formed cli.v1 document: bad JSON, a missing version or command
    /// table, or a field outside the vocabulary.
    pub fn parse(text: &str) -> Result<Self, SchemaError> {
        let document = JsonValue::parse(text)
            .map_err(|error| SchemaError::MalformedSchema(error.to_string()))?;
        let version = document
            .get("version")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| {
                SchemaError::MalformedSchema("the document carries no u64 `version`".to_owned())
            })?;
        let version = u32::try_from(version)
            .map_err(|_| SchemaError::MalformedSchema("`version` exceeds u32".to_owned()))?;
        let commands_value = document.get("commands").ok_or_else(|| {
            SchemaError::MalformedSchema("the document carries no `commands` table".to_owned())
        })?;
        let JsonValue::Object(commands) = commands_value else {
            return Err(SchemaError::MalformedSchema(
                "`commands` is an object".to_owned(),
            ));
        };
        let commands = commands
            .iter()
            .map(|(name, shape)| command_schema(name, shape))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { version, commands })
    }

    /// The schema for `command`, if the document covers it.
    #[must_use]
    pub fn command(&self, command: &str) -> Option<&CommandSchema> {
        self.commands.iter().find(|shape| shape.name == command)
    }

    /// Validate `value` as the one JSON object `command`'s `--json` run
    /// emits. The field set must be exactly the schema's: every required
    /// field present (nullable fields included, `null` where empty), no
    /// extra fields, every value's kind matching.
    ///
    /// # Errors
    ///
    /// Returns the first [`SchemaError`] the object drifts with — the
    /// planted-bug controls in `tests/cli_json.rs` prove each variant
    /// fires.
    pub fn validate(&self, value: &JsonValue, command: &str) -> Result<(), SchemaError> {
        let shape = self
            .command(command)
            .ok_or_else(|| SchemaError::UnknownCommand(command.to_owned()))?;
        validate_object(value, &shape.fields, command)
    }
}

/// Parse one command's shape out of the document's `commands` table.
fn command_schema(name: &str, shape: &JsonValue) -> Result<CommandSchema, SchemaError> {
    let Some(JsonValue::Array(fields)) = shape.get("fields") else {
        return Err(SchemaError::MalformedSchema(format!(
            "`{name}` carries no `fields` array"
        )));
    };
    let fields = fields
        .iter()
        .map(|entry| field_schema(name, entry))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CommandSchema {
        name: name.to_owned(),
        fields,
    })
}

/// Parse one field entry of a shape's `fields` array.
fn field_schema(command: &str, entry: &JsonValue) -> Result<FieldSchema, SchemaError> {
    let name = entry
        .get("name")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            SchemaError::MalformedSchema(format!("a `{command}` field carries no `name` string"))
        })?
        .to_owned();
    let kind_label = entry
        .get("type")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            SchemaError::MalformedSchema(format!(
                "the `{command}` field `{name}` carries no `type` string"
            ))
        })?;
    let nullable = entry
        .get("nullable")
        .is_some_and(|value| value == &JsonValue::Bool(true));
    let kind = match kind_label {
        "string" => FieldKind::Str,
        "u64" => FieldKind::Uint,
        "bool" => FieldKind::Bool,
        "array<string>" => FieldKind::ArrayOfStr,
        "array<object>" => {
            let Some(JsonValue::Array(items)) = entry.get("item_fields") else {
                return Err(SchemaError::MalformedSchema(format!(
                    "the `{command}` field `{name}` needs `item_fields`"
                )));
            };
            let items = items
                .iter()
                .map(|item| field_schema(&format!("{name}[]"), item))
                .collect::<Result<Vec<_>, _>>()?;
            FieldKind::ArrayOfObj(items)
        }
        other => {
            return Err(SchemaError::MalformedSchema(format!(
                "the `{command}` field `{name}` uses unknown type `{other}`"
            )));
        }
    };
    Ok(FieldSchema {
        name,
        kind,
        nullable,
    })
}

/// Validate one object against `fields`, naming drift by `path`.
fn validate_object(
    value: &JsonValue,
    fields: &[FieldSchema],
    path: &str,
) -> Result<(), SchemaError> {
    let JsonValue::Object(entries) = value else {
        return Err(SchemaError::WrongKind {
            path: path.to_owned(),
            expected: "object".to_owned(),
            found: FieldKind::found_label(value).to_owned(),
        });
    };
    for field in fields {
        let found = entries.iter().find(|(name, _)| name == &field.name);
        match found {
            None => {
                return Err(SchemaError::MissingField {
                    path: path.to_owned(),
                    field: field.name.clone(),
                });
            }
            Some((_, field_value)) => {
                if field_value == &JsonValue::Null {
                    if field.nullable {
                        continue;
                    }
                    return Err(SchemaError::WrongKind {
                        path: format!("{path}.{}", field.name),
                        expected: field.kind.label().to_owned(),
                        found: "null".to_owned(),
                    });
                }
                validate_kind(field_value, &field.kind, &format!("{path}.{}", field.name))?;
            }
        }
    }
    for (name, _) in entries {
        if !fields.iter().any(|field| field.name == *name) {
            return Err(SchemaError::ExtraField {
                path: path.to_owned(),
                field: name.clone(),
            });
        }
    }
    Ok(())
}

/// Validate one value's kind, recursing through the two array kinds.
fn validate_kind(value: &JsonValue, kind: &FieldKind, path: &str) -> Result<(), SchemaError> {
    match (value, kind) {
        (JsonValue::Str(_), FieldKind::Str)
        | (JsonValue::Uint(_), FieldKind::Uint)
        | (JsonValue::Bool(_), FieldKind::Bool) => Ok(()),
        (JsonValue::Array(items), FieldKind::ArrayOfStr) => {
            for (index, item) in items.iter().enumerate() {
                if !matches!(item, JsonValue::Str(_)) {
                    return Err(SchemaError::WrongKind {
                        path: format!("{path}[{index}]"),
                        expected: "string".to_owned(),
                        found: FieldKind::found_label(item).to_owned(),
                    });
                }
            }
            Ok(())
        }
        (JsonValue::Array(items), FieldKind::ArrayOfObj(fields)) => {
            for (index, item) in items.iter().enumerate() {
                validate_object(item, fields, &format!("{path}[{index}]"))?;
            }
            Ok(())
        }
        _ => Err(SchemaError::WrongKind {
            path: path.to_owned(),
            expected: kind.label().to_owned(),
            found: FieldKind::found_label(value).to_owned(),
        }),
    }
}

/// The `du` object: the §1.4 accounting, field-for-field what
/// `DuReport::to_text` prints, plus the exact decomposition the text
/// prints in parentheses.
#[must_use]
pub fn du_object(report: &DuReport) -> JsonValue {
    let usage = &report.usage;
    JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("du".to_owned())),
        (
            "dir".to_owned(),
            JsonValue::Str(report.dir.display().to_string()),
        ),
        ("files".to_owned(), JsonValue::Uint(usage.file_count)),
        ("logical".to_owned(), JsonValue::Uint(usage.logical)),
        ("on_disk".to_owned(), JsonValue::Uint(usage.on_disk)),
        ("shared".to_owned(), JsonValue::Uint(usage.shared)),
        ("sparse".to_owned(), JsonValue::Uint(usage.sparse)),
        (
            "shared_extents".to_owned(),
            JsonValue::Uint(usage.shared_extents),
        ),
        (
            "savings_tenths".to_owned(),
            JsonValue::Uint(report.savings_tenths()),
        ),
    ])
}

/// The `stats` object: the cumulative usage snapshot's three sections —
/// wrap cache, records store, latest build report — with absent artifacts
/// as zero counts and `null` report rows.
#[must_use]
pub fn stats_object(report: &StatsReport) -> JsonValue {
    let optional = |value: Option<u64>| value.map_or(JsonValue::Null, JsonValue::Uint);
    JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("stats".to_owned())),
        (
            "root".to_owned(),
            JsonValue::Str(report.root.display().to_string()),
        ),
        (
            "wrap_entries".to_owned(),
            JsonValue::Uint(report.wrap_entries),
        ),
        ("wrap_bytes".to_owned(), JsonValue::Uint(report.wrap_bytes)),
        (
            "store_present".to_owned(),
            JsonValue::Bool(report.store_present),
        ),
        (
            "store_bytes".to_owned(),
            JsonValue::Uint(report.store_bytes),
        ),
        ("store_records".to_owned(), optional(report.store_records)),
        (
            "store_arena_records".to_owned(),
            optional(report.store_arena_records),
        ),
        (
            "report_present".to_owned(),
            JsonValue::Bool(report.report_present),
        ),
        ("report_units".to_owned(), optional(report.report_units)),
        ("report_reused".to_owned(), optional(report.report_reused)),
        ("report_rebuilt".to_owned(), optional(report.report_rebuilt)),
    ])
}

/// The `clean` object: one row per artifact category under the
/// checkout's `target/`, field-for-field what `CleanOutcome::render`
/// prints.
#[must_use]
pub fn clean_object(outcome: &CleanOutcome) -> JsonValue {
    let sections = outcome
        .sections
        .iter()
        .map(|section| {
            JsonValue::Object(vec![
                ("name".to_owned(), JsonValue::Str(section.name.to_owned())),
                (
                    "path".to_owned(),
                    JsonValue::Str(section.path.display().to_string()),
                ),
                ("present".to_owned(), JsonValue::Bool(section.present)),
                ("files".to_owned(), JsonValue::Uint(section.files)),
                ("bytes".to_owned(), JsonValue::Uint(section.bytes)),
                ("removed".to_owned(), JsonValue::Bool(section.removed)),
            ])
        })
        .collect();
    JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("clean".to_owned())),
        (
            "root".to_owned(),
            JsonValue::Str(outcome.root.display().to_string()),
        ),
        ("dry_run".to_owned(), JsonValue::Bool(outcome.dry_run)),
        ("sections".to_owned(), JsonValue::Array(sections)),
    ])
}

/// The `gc` object: the collection's report numbers, with `dry_run`
/// naming whether the numbers were computed without reaping.
#[must_use]
pub fn gc_object(root: &Path, report: &GcReport, dry_run: bool) -> JsonValue {
    JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("gc".to_owned())),
        (
            "root".to_owned(),
            JsonValue::Str(root.display().to_string()),
        ),
        ("dry_run".to_owned(), JsonValue::Bool(dry_run)),
        (
            "leases_live".to_owned(),
            JsonValue::Uint(u64::try_from(report.leases_live).unwrap_or(u64::MAX)),
        ),
        (
            "leases_stale".to_owned(),
            JsonValue::Uint(u64::try_from(report.leases_stale).unwrap_or(u64::MAX)),
        ),
        (
            "leases_refused".to_owned(),
            JsonValue::Uint(u64::try_from(report.leases_refused).unwrap_or(u64::MAX)),
        ),
        (
            "roots".to_owned(),
            JsonValue::Uint(u64::try_from(report.roots).unwrap_or(u64::MAX)),
        ),
        (
            "kept".to_owned(),
            JsonValue::Uint(u64::try_from(report.kept).unwrap_or(u64::MAX)),
        ),
        (
            "collected".to_owned(),
            JsonValue::Uint(u64::try_from(report.collected).unwrap_or(u64::MAX)),
        ),
        (
            "reclaimed".to_owned(),
            JsonValue::Uint(u64::try_from(report.reclaimed).unwrap_or(u64::MAX)),
        ),
        (
            "retired_unlinked".to_owned(),
            JsonValue::Uint(u64::try_from(report.retired_unlinked).unwrap_or(u64::MAX)),
        ),
        (
            "retired_pending".to_owned(),
            JsonValue::Uint(u64::try_from(report.retired_pending).unwrap_or(u64::MAX)),
        ),
        ("generation".to_owned(), JsonValue::Uint(report.generation)),
    ])
}

/// The `verify` object: the read-only store integrity walk's answer,
/// field-for-field what `VerifyOutcome::render` prints.
#[must_use]
pub fn verify_object(outcome: &VerifyOutcome) -> JsonValue {
    let findings = outcome
        .findings
        .iter()
        .map(|finding| {
            JsonValue::Object(vec![
                ("kind".to_owned(), JsonValue::Str(finding.kind.to_owned())),
                ("offset".to_owned(), JsonValue::Uint(finding.offset)),
            ])
        })
        .collect();
    JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("verify".to_owned())),
        (
            "path".to_owned(),
            JsonValue::Str(outcome.path.display().to_string()),
        ),
        ("present".to_owned(), JsonValue::Bool(outcome.present)),
        ("clean".to_owned(), JsonValue::Bool(outcome.clean)),
        ("generation".to_owned(), JsonValue::Uint(outcome.generation)),
        (
            "segments_walked".to_owned(),
            JsonValue::Uint(outcome.segments_walked),
        ),
        (
            "records_checked".to_owned(),
            JsonValue::Uint(outcome.records_checked),
        ),
        ("findings".to_owned(), JsonValue::Array(findings)),
    ])
}

/// The `repair` object: the store repair's answer, field-for-field what
/// `RepairOutcome::render` prints, with the remaining findings in the same
/// shape `verify_object` uses.
#[must_use]
pub fn repair_object(outcome: &RepairOutcome) -> JsonValue {
    let findings = outcome
        .findings
        .iter()
        .map(|finding| {
            JsonValue::Object(vec![
                ("kind".to_owned(), JsonValue::Str(finding.kind.to_owned())),
                ("offset".to_owned(), JsonValue::Uint(finding.offset)),
            ])
        })
        .collect();
    JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("repair".to_owned())),
        (
            "path".to_owned(),
            JsonValue::Str(outcome.path.display().to_string()),
        ),
        ("present".to_owned(), JsonValue::Bool(outcome.present)),
        (
            "trimmed_bytes".to_owned(),
            JsonValue::Uint(outcome.trimmed_bytes),
        ),
        ("head_reset".to_owned(), JsonValue::Bool(outcome.head_reset)),
        ("findings".to_owned(), JsonValue::Array(findings)),
    ])
}

/// The `doctor` object: the environment readiness rows, field-for-field
/// what `DoctorReport::render` prints.
#[must_use]
pub fn doctor_object(report: &DoctorReport) -> JsonValue {
    let rows = report
        .rows
        .iter()
        .map(|row| {
            JsonValue::Object(vec![
                ("name".to_owned(), JsonValue::Str(row.name.to_owned())),
                (
                    "status".to_owned(),
                    JsonValue::Str(row.status.label().to_owned()),
                ),
                ("reason".to_owned(), JsonValue::Str(row.reason.clone())),
            ])
        })
        .collect();
    JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("doctor".to_owned())),
        (
            "root".to_owned(),
            JsonValue::Str(report.root.display().to_string()),
        ),
        ("ready".to_owned(), JsonValue::Bool(report.ready())),
        ("rows".to_owned(), JsonValue::Array(rows)),
    ])
}

/// The `why` object: one entry per unit in the latest generation (scoped
/// to `package` exactly like the text report), each with its rerun
/// verdict and the changed groups' digest diffs.
#[must_use]
pub fn why_object(root: &Path, summary: &WhySummary, package: Option<&str>) -> JsonValue {
    let units = summary
        .units
        .iter()
        .filter(|unit| package.is_none_or(|scope| unit.package == scope))
        .map(why_unit_object)
        .collect();
    JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("why".to_owned())),
        (
            "root".to_owned(),
            JsonValue::Str(root.display().to_string()),
        ),
        (
            "package".to_owned(),
            package.map_or(JsonValue::Null, |scope| JsonValue::Str(scope.to_owned())),
        ),
        (
            "scoped".to_owned(),
            if package.is_some() {
                let scoped = summary
                    .units
                    .iter()
                    .filter(|unit| package.is_some_and(|scope| unit.package == scope))
                    .count();
                JsonValue::Uint(u64::try_from(scoped).unwrap_or(u64::MAX))
            } else {
                JsonValue::Null
            },
        ),
        ("units".to_owned(), JsonValue::Array(units)),
    ])
}

/// One unit's entry in the `why` object: the verdict and the changed
/// groups (in plan order), each with its added/removed digest lists.
fn why_unit_object(unit: &UnitWhy) -> JsonValue {
    let changed: Vec<JsonValue> = Group::ALL
        .iter()
        .filter_map(|group| match unit.report.group(*group) {
            smelt_cas::GroupDiff::Changed { added, removed } => Some(JsonValue::Object(vec![
                (
                    "group".to_owned(),
                    JsonValue::Str(group_name(*group).to_owned()),
                ),
                (
                    "added".to_owned(),
                    JsonValue::Array(
                        added
                            .iter()
                            .map(|key| JsonValue::Str(key.to_string()))
                            .collect(),
                    ),
                ),
                (
                    "removed".to_owned(),
                    JsonValue::Array(
                        removed
                            .iter()
                            .map(|key| JsonValue::Str(key.to_string()))
                            .collect(),
                    ),
                ),
            ])),
            smelt_cas::GroupDiff::Unchanged => None,
        })
        .collect();
    JsonValue::Object(vec![
        ("package".to_owned(), JsonValue::Str(unit.package.clone())),
        ("name".to_owned(), JsonValue::Str(unit.name.clone())),
        (
            "unit_key".to_owned(),
            JsonValue::Str(unit.unit_key.to_string()),
        ),
        ("reran".to_owned(), JsonValue::Bool(unit.rebuilt)),
        ("changed".to_owned(), JsonValue::Array(changed)),
    ])
}

/// The `build` object (dev profile): the build lifecycle's answer — the
/// generation, the no-op verdict, one entry per unit — with the release
/// export fields carried as `null` (the command did not export).
#[must_use]
pub fn build_object(root: &Path, report: &BuildReport) -> JsonValue {
    build_fields(
        root,
        "dev",
        report.generation,
        report.already_built,
        &report.units,
        None,
    )
}

/// The `build` object (release profile): the same build answer at the
/// release profile, plus the §2.5.6 export's fields — the artifact path,
/// the content UUID, the ingot count, the bytes, and the export mode.
#[must_use]
pub fn release_object(root: &Path, export: &ReleaseExport) -> JsonValue {
    build_fields(
        root,
        "release",
        export.generation,
        export.already_built,
        &export.units,
        Some(export),
    )
}

/// The shared `build`-object body; `export` carries the release-only
/// fields when the lifecycle exported (§5 W22/W23), `None` leaves them
/// `null`.
fn build_fields(
    root: &Path,
    profile: &str,
    generation: u64,
    already_built: bool,
    units: &[UnitOutcome],
    export: Option<&ReleaseExport>,
) -> JsonValue {
    let units = units.iter().map(unit_object).collect();
    let export_field = |pick: fn(&ReleaseExport) -> JsonValue| export.map_or(JsonValue::Null, pick);
    JsonValue::Object(vec![
        ("command".to_owned(), JsonValue::Str("build".to_owned())),
        ("profile".to_owned(), JsonValue::Str(profile.to_owned())),
        (
            "root".to_owned(),
            JsonValue::Str(root.display().to_string()),
        ),
        ("generation".to_owned(), JsonValue::Uint(generation)),
        ("already_built".to_owned(), JsonValue::Bool(already_built)),
        ("units".to_owned(), JsonValue::Array(units)),
        (
            "artifact".to_owned(),
            export_field(|export| JsonValue::Str(export.artifact.display().to_string())),
        ),
        (
            "uuid".to_owned(),
            export_field(|export| JsonValue::Str(export.uuid.to_string())),
        ),
        (
            "ingots".to_owned(),
            export_field(|export| JsonValue::Uint(u64::from(export.ingot_count))),
        ),
        (
            "bytes".to_owned(),
            export_field(|export| JsonValue::Uint(u64::try_from(export.bytes).unwrap_or(u64::MAX))),
        ),
        (
            "export_mode".to_owned(),
            export_field(|export| {
                JsonValue::Str(
                    match export.mode {
                        crate::release::ExportMode::Cold { .. } => "cold",
                        crate::release::ExportMode::Incremental { .. } => "incremental",
                    }
                    .to_owned(),
                )
            }),
        ),
    ])
}

/// One unit's entry in the `build` object.
fn unit_object(unit: &UnitOutcome) -> JsonValue {
    JsonValue::Object(vec![
        ("package".to_owned(), JsonValue::Str(unit.package.clone())),
        ("name".to_owned(), JsonValue::Str(unit.name.clone())),
        (
            "profile".to_owned(),
            JsonValue::Str(
                match unit.profile {
                    Profile::Dev => "dev",
                    Profile::Release => "release",
                }
                .to_owned(),
            ),
        ),
        ("rebuilt".to_owned(), JsonValue::Bool(unit.rebuilt)),
        (
            "rlib".to_owned(),
            JsonValue::Str(unit.rlib.display().to_string()),
        ),
        (
            "output_key".to_owned(),
            JsonValue::Str(unit.output_key.to_string()),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::{FieldKind, JsonValue, SCHEMA_TEXT, SCHEMA_VERSION, Schema, du_object};
    use crate::du::DuReport;
    use smelt_cas::Usage;
    use std::path::PathBuf;

    #[test]
    fn objects_render_in_field_order_and_round_trip() {
        let object = JsonValue::Object(vec![
            ("b".to_owned(), JsonValue::Uint(2)),
            ("a".to_owned(), JsonValue::Str("x".to_owned())),
        ]);
        assert_eq!(object.to_string(), r#"{"b":2,"a":"x"}"#);
        let parsed = JsonValue::parse(&object.to_string()).expect("round trips");
        assert_eq!(parsed, object);
    }

    #[test]
    fn strings_escape_and_round_trip() {
        let text = "quote \" backslash \\ newline \n tab \t nul \u{0} unicode ünïcode 😀";
        let value = JsonValue::Str(text.to_owned());
        let rendered = value.to_string();
        let parsed = JsonValue::parse(&rendered).expect("the escaped string parses");
        assert_eq!(parsed, value);
        // The escapes are the RFC's short forms; the control is \u.
        assert!(rendered.contains("\\n") && rendered.contains("\\u0000"));
    }

    #[test]
    fn surrogate_pairs_round_trip() {
        let value = JsonValue::Str("\u{1F600}".to_owned());
        // Force the pair through the parser with explicit \u escapes.
        let encoded = "\"\\uD83D\\uDE00\"";
        assert_eq!(JsonValue::parse(encoded).expect("pair parses"), value);
        assert!(
            JsonValue::parse("\"\\uD83D\"").is_err(),
            "lone high surrogate refused"
        );
        assert!(
            JsonValue::parse("\"\\uDE00\"").is_err(),
            "lone low surrogate refused"
        );
    }

    #[test]
    fn parse_errors_carry_the_byte_offset() {
        let error = JsonValue::parse("{} trailing").expect_err("trailing bytes refused");
        assert_eq!(error.pos(), 4);
        assert!(error.reason().contains("trailing"));
        assert!(JsonValue::parse("[1,]").is_err(), "trailing comma refused");
        assert!(JsonValue::parse("-3").is_err(), "negative refused");
        assert!(JsonValue::parse("1.5").is_err(), "float refused");
        assert!(
            JsonValue::parse("{\"a\":}").is_err(),
            "valueless field refused"
        );
    }

    #[test]
    fn schema_parse_and_validate() {
        let schema = Schema::parse(SCHEMA_TEXT).expect("the embedded schema parses");
        assert_eq!(schema.version, SCHEMA_VERSION);
        let du = schema.command("du").expect("du is covered");
        assert_eq!(du.name, "du");
        assert!(
            du.fields
                .iter()
                .any(|field| field.name == "savings_tenths" && field.kind == FieldKind::Uint),
        );
        assert!(schema.validate(&JsonValue::Null, "du").is_err());
        assert!(
            schema
                .validate(&JsonValue::Array(Vec::new()), "du")
                .is_err()
        );
    }

    #[test]
    fn the_du_object_matches_the_text_report_numbers() {
        let usage = Usage {
            logical: 4096,
            on_disk: 2048,
            shared: 2048,
            file_count: 2,
            shared_extents: 2048,
            sparse: 0,
        };
        let report = DuReport {
            dir: PathBuf::from("fixture"),
            usage,
        };
        let object = du_object(&report);
        assert_eq!(
            object.get("logical").and_then(JsonValue::as_u64),
            Some(4096)
        );
        assert_eq!(object.get("files").and_then(JsonValue::as_u64), Some(2));
        // 2048/4096 = 50.0%.
        assert_eq!(
            object.get("savings_tenths").and_then(JsonValue::as_u64),
            Some(500)
        );
        // The same numbers the text report prints.
        let text = report.to_text();
        assert!(text.contains("50.0%"), "{text}");
    }

    #[test]
    fn every_schema_command_covers_its_emitters_field_set() {
        let schema = Schema::parse(SCHEMA_TEXT).expect("the schema parses");
        for command in ["du", "why", "build", "replay"] {
            let shape = schema.command(command).expect("the command is covered");
            assert!(
                shape
                    .fields
                    .iter()
                    .any(|field| field.name == "command" && field.kind == FieldKind::Str),
                "every object names its command"
            );
        }
        // The build shape's release fields are nullable: a dev build's
        // object carries them as null (§5 W22/W23's export absent).
        let build = schema.command("build").expect("build is covered");
        let artifact = build
            .fields
            .iter()
            .find(|field| field.name == "artifact")
            .expect("artifact is a field");
        assert!(artifact.nullable);
        assert_eq!(artifact.kind, FieldKind::Str);
        let units = build
            .fields
            .iter()
            .find(|field| field.name == "units")
            .expect("units is a field");
        assert!(matches!(units.kind, FieldKind::ArrayOfObj(_)));
    }
}
