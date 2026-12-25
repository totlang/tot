//! YAML input and output.
//!
//! Reading resolves aliases and inlines them, applies merge keys, and refuses the three things
//! tot has no equivalent for: tags, non-string keys, and multi-document streams. Writing loses
//! nothing but a float's spelling — `1.00` comes back `1.0`, and `Float` equality is lexical.
//! Behind the `yaml` feature because it pulls the one third-party parser involved.
//!
//! **Writing is done here rather than by that parser's own emitter**, because what a YAML
//! string means depends on who reads it. YAML 1.1 reads a plain `yes`, `no`, `on`, `off`, `y`,
//! or `n` as a boolean, `1_000` and `1:30` as integers, and `2024-01-01` as a date; YAML 1.2
//! reads all of them as strings, and an emitter written for 1.2 leaves them unquoted. Most
//! readers in the wild are still 1.1, so a tot string written that way stopped being a string
//! on arrival. A string is written plain here only when no version of YAML could read it as
//! anything else.

use std::fmt::Write as _;

use crate::convert::{at, child, index};
use crate::error::ConvertError;
use crate::value::{Float, Integer, Map, Value};

/// Reads a YAML document as a [`Value`].
pub fn from_str(src: &str) -> Result<Value, ConvertError> {
    let yaml: yaml_serde::Value =
        yaml_serde::from_str(src).map_err(|e| ConvertError::new(e.to_string()))?;
    yaml_to_tot(&yaml, "")
}

/// Writes a [`Value`] as YAML.
pub fn to_string(value: &Value) -> Result<String, ConvertError> {
    let mut writer = Writer {
        out: String::new(),
        path: Vec::new(),
    };
    match value {
        Value::Object(map) if !map.is_empty() => writer.mapping(map, 0, false)?,
        Value::Array(items) if !items.is_empty() => writer.sequence(items, 0, false)?,
        scalar => {
            writer.scalar(scalar, INDENT)?;
            writer.out.push('\n');
        }
    }
    Ok(writer.out)
}

fn yaml_to_tot(value: &yaml_serde::Value, path: &str) -> Result<Value, ConvertError> {
    use yaml_serde::Value as Y;
    Ok(match value {
        Y::Null => Value::Null,
        Y::Bool(b) => Value::Bool(*b),
        Y::String(s) => Value::String(s.clone()),
        Y::Number(n) => {
            if n.is_i64() {
                Value::Integer(Integer::from_i64(n.as_i64().expect("is_i64")))
            } else if n.is_u64() {
                Value::Integer(Integer::from_u64(n.as_u64().expect("is_u64")))
            } else {
                let f = n
                    .as_f64()
                    .ok_or_else(|| at(path, "unrepresentable number"))?;
                Value::Float(
                    Float::from_f64(f)
                        .ok_or_else(|| at(path, &format!("tot cannot write the float `{f}`")))?,
                )
            }
        }
        Y::Sequence(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(i, item)| yaml_to_tot(item, &index(path, i)))
                .collect::<Result<_, _>>()?,
        ),
        Y::Mapping(mapping) => {
            let mut map = Map::new();
            let mut merges = Vec::new();
            for (key, member) in mapping {
                let Y::String(key) = key else {
                    return Err(at(
                        path,
                        "tot keys are always strings, and this mapping has one that is not",
                    ));
                };
                if key == MERGE {
                    merges.push(member);
                    continue;
                }
                let value = yaml_to_tot(member, &child(path, key))?;
                if !map.insert(key.clone(), value) {
                    return Err(at(path, &format!("duplicate key `{key}`")));
                }
            }
            // After the mapping's own members, so that those keep the order they were written
            // in and win over anything merged in, wherever the `<<` stood.
            for merge in merges {
                merge_into(&mut map, merge, &child(path, MERGE))?;
            }
            Value::Object(map)
        }
        Y::Tagged(tagged) => {
            return Err(at(
                path,
                &format!("tot has no equivalent for the YAML tag `{}`", tagged.tag),
            ));
        }
    })
}

/// YAML's merge key: `<<: *base` is how a mapping says "and everything `base` has".
///
/// An alias is only half of that idiom. Resolving the alias and leaving the `<<` behind made a
/// member named `<<` holding a copy — a document that read without complaint, and meant
/// something no YAML tool would agree with.
///
/// The parser's value does not record whether a key was quoted, so one spelled `"<<"` is taken
/// for a merge as well.
const MERGE: &str = "<<";

/// Adds what a `<<` names to `map`: the members of one mapping, or of each in a list, skipping
/// any the map already has. Earlier wins, as YAML has it. Anything else is refused, since
/// there is nothing a scalar could be merging.
///
/// Done here rather than with the parser's own `apply_merge`, which takes the key out by
/// swapping the last member into its place and so reorders the mapping it was written in.
fn merge_into(map: &mut Map, merge: &yaml_serde::Value, path: &str) -> Result<(), ConvertError> {
    use yaml_serde::Value as Y;
    match merge {
        // Read as a value first, so that a merged mapping's own `<<` is already applied.
        Y::Mapping(_) => {
            let Value::Object(members) = yaml_to_tot(merge, path)? else {
                unreachable!("a mapping reads as an object");
            };
            for (key, member) in members {
                if !map.contains_key(&key) {
                    map.insert(key, member);
                }
            }
            Ok(())
        }
        Y::Sequence(sources) => {
            for (i, source) in sources.iter().enumerate() {
                match source {
                    Y::Mapping(_) => merge_into(map, source, &index(path, i))?,
                    _ => return Err(not_mergeable(&index(path, i))),
                }
            }
            Ok(())
        }
        _ => Err(not_mergeable(path)),
    }
}

fn not_mergeable(path: &str) -> ConvertError {
    at(
        path,
        "`<<` merges a mapping or a list of mappings, and this is neither",
    )
}

// --- writing ----------------------------------------------------------------------------------

/// How far each level of a mapping is indented.
const INDENT: usize = 2;

/// The longest key written as `key: value`. A YAML parser gives up looking for the `:` of an
/// implicit key after 1024 characters, so a longer one takes the explicit `? key` form.
const SIMPLE_KEY: usize = 512;

/// The plain scalars some version of YAML reads as a boolean or a null, compared without
/// regard to case. `~` is the other spelling of null, and cannot be written plain anyway.
const RESERVED: [&str; 9] = ["y", "n", "yes", "no", "on", "off", "true", "false", "null"];

/// One step on the way to the value being written, kept so that a refusal can name where it
/// was without every value that is *not* refused paying for a path string.
enum Step<'v> {
    Key(&'v str),
    Index(usize),
}

struct Writer<'v> {
    out: String,
    path: Vec<Step<'v>>,
}

impl<'v> Writer<'v> {
    /// The members of an object that has some, one to a line at `indent`.
    ///
    /// `placed` is for the object that is an element of a sequence: its first member goes on
    /// the line the `- ` already opened.
    fn mapping(&mut self, map: &'v Map, indent: usize, placed: bool) -> Result<(), ConvertError> {
        for (i, (key, member)) in map.iter().enumerate() {
            if i > 0 || !placed {
                self.pad(indent);
            }
            let start = self.out.len();
            self.key(key);
            if self.out.len() - start > SIMPLE_KEY {
                self.out.insert_str(start, "? ");
                self.out.push('\n');
                self.pad(indent);
            }
            self.out.push(':');

            self.path.push(Step::Key(key));
            match member {
                Value::Object(inner) if !inner.is_empty() => {
                    self.out.push('\n');
                    self.mapping(inner, indent + INDENT, false)?;
                }
                // A sequence under a key sits at the key's own indentation. The `- ` is
                // already enough to tell the two apart, and it is how YAML is usually written.
                Value::Array(items) if !items.is_empty() => {
                    self.out.push('\n');
                    self.sequence(items, indent, false)?;
                }
                scalar => {
                    self.out.push(' ');
                    self.scalar(scalar, indent + INDENT)?;
                    self.out.push('\n');
                }
            }
            self.path.pop();
        }
        Ok(())
    }

    /// The elements of an array that has some, each behind a `- ` at `indent`.
    fn sequence(
        &mut self,
        items: &'v [Value],
        indent: usize,
        placed: bool,
    ) -> Result<(), ConvertError> {
        for (i, item) in items.iter().enumerate() {
            if i > 0 || !placed {
                self.pad(indent);
            }
            self.out.push_str("- ");

            self.path.push(Step::Index(i));
            match item {
                Value::Object(inner) if !inner.is_empty() => {
                    self.mapping(inner, indent + INDENT, true)?;
                }
                Value::Array(inner) if !inner.is_empty() => {
                    self.sequence(inner, indent + INDENT, true)?;
                }
                scalar => {
                    self.scalar(scalar, indent + INDENT)?;
                    self.out.push('\n');
                }
            }
            self.path.pop();
        }
        Ok(())
    }

    /// Anything that fits on the line it starts on: a scalar, or an empty collection.
    /// `indent` is where the lines of a block string go.
    fn scalar(&mut self, value: &Value, indent: usize) -> Result<(), ConvertError> {
        match value {
            Value::Null => self.out.push_str("null"),
            Value::Bool(true) => self.out.push_str("true"),
            Value::Bool(false) => self.out.push_str("false"),
            Value::Integer(i) => {
                // Written from the number rather than the lexeme, so `-0` is `0`. A wider one
                // is refused: YAML sets no limit, but the readers that exist take what does
                // not fit a machine integer for a float, and the digits would be gone.
                if let Some(n) = i.as_i64() {
                    let _ = write!(self.out, "{n}");
                } else if let Some(n) = i.as_u64() {
                    let _ = write!(self.out, "{n}");
                } else {
                    return Err(at(
                        &self.location(),
                        &format!("`{}` does not fit in a 64-bit YAML integer", i.as_str()),
                    ));
                }
            }
            Value::Float(f) => float(&mut self.out, f),
            Value::String(s) => string(&mut self.out, s, indent),
            Value::Array(_) => self.out.push_str("[]"),
            Value::Object(_) => self.out.push_str("{}"),
        }
        Ok(())
    }

    fn key(&mut self, key: &str) {
        if is_plain(key) {
            self.out.push_str(key);
        } else {
            quoted(&mut self.out, key);
        }
    }

    fn pad(&mut self, indent: usize) {
        self.out.extend(std::iter::repeat_n(' ', indent));
    }

    /// The path to the value being written, spelled the way a path spells one.
    fn location(&self) -> String {
        self.path
            .iter()
            .fold(String::new(), |path, step| match step {
                Step::Key(key) => child(&path, key),
                Step::Index(i) => index(&path, *i),
            })
    }
}

/// A float, by its value.
///
/// The spelling is the shortest that reads back as the same number, which is what "loses
/// nothing but the spelling" promises. An exponent gets a `.` before it and a sign after:
/// YAML 1.1 only calls something a float when it has both, so `1e300` written the short way
/// arrives at half the readers there are as a string.
fn float(out: &mut String, float: &Float) {
    let text = format!("{:?}", float.as_f64());
    match text.split_once('e') {
        None => out.push_str(&text),
        Some((mantissa, exponent)) => {
            out.push_str(mantissa);
            if !mantissa.contains('.') {
                out.push_str(".0");
            }
            out.push('e');
            if !exponent.starts_with('-') {
                out.push('+');
            }
            out.push_str(exponent);
        }
    }
}

/// A string value: plain when nothing could mistake it, a block when it has lines worth
/// keeping as lines, and quoted otherwise.
fn string(out: &mut String, s: &str, indent: usize) {
    if is_plain(s) {
        out.push_str(s);
    } else if is_block(s) {
        block(out, s, indent);
    } else {
        quoted(out, s);
    }
}

/// Whether `s` means the same string to every YAML reader when written with no quotes.
///
/// This is deliberately narrower than what YAML allows. It has to start with a letter, `_`, or
/// `/`, which rules out every number, date, and indicator at once — nothing YAML resolves to
/// another type starts that way except the words in [`RESERVED`]. After that it may hold
/// letters, digits, a few marks that are never syntax inside a word, and single spaces. A `:`
/// is syntax only before a space or at the end, and a `#` only after a space, so the first is
/// allowed where it is harmless and the second not at all. Anything else is quoted, which
/// costs two characters and is never wrong.
fn is_plain(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || matches!(first, '_' | '/')) {
        return false;
    }
    let mut previous = first;
    for c in chars {
        let allowed =
            c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '-' | '+' | '@' | ':' | ' ');
        if !allowed || (c == ' ' && matches!(previous, ':' | ' ')) {
            return false;
        }
        previous = c;
    }
    !matches!(previous, ':' | ' ') && !RESERVED.iter().any(|word| s.eq_ignore_ascii_case(word))
}

/// Whether `c` may appear as itself in YAML. The rest have to be escaped, which only a
/// double-quoted string can do: control characters, and the handful of others a parser either
/// rejects or takes for a line break.
fn is_printable(c: char) -> bool {
    !matches!(
        c,
        '\0'..='\u{8}' | '\u{a}'..='\u{1f}' | '\u{7f}'..='\u{9f}'
            | '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
    )
}

/// Whether `s` can be a literal block: `|` and then its lines, indented.
///
/// That is the readable form for a string with lines in it, and it is exact only for the
/// tidy ones. The parser works out a block's indentation from its first line, so that line has
/// to have text and may not start with a space. A space before a line break is kept by the
/// parser and stripped by half the editors a file passes through. And a block has no escapes,
/// so every character has to be one YAML takes as written.
fn is_block(s: &str) -> bool {
    let body = s.trim_end_matches('\n');
    s.contains('\n')
        && !body.is_empty()
        && !body.starts_with([' ', '\t', '\n'])
        && body
            .split('\n')
            .all(|line| !line.ends_with([' ', '\t']) && line.chars().all(is_printable))
}

/// Writes `s` as a literal block whose lines sit at `indent`. The caller ends the last line.
fn block(out: &mut String, s: &str, indent: usize) {
    let body = s.trim_end_matches('\n');
    // What follows the `|` says what becomes of the line breaks at the end: `-` for none,
    // nothing for exactly one, and `+` to keep however many there are.
    let trailing = s.len() - body.len();
    out.push('|');
    match trailing {
        0 => out.push('-'),
        1 => {}
        _ => out.push('+'),
    }
    for line in body.split('\n') {
        out.push('\n');
        // A blank line stays blank, since indenting it would put a space before a break.
        if !line.is_empty() {
            out.extend(std::iter::repeat_n(' ', indent));
            out.push_str(line);
        }
    }
    for _ in 1..trailing {
        out.push('\n');
    }
}

/// Writes `s` double-quoted, the one YAML style that can spell any string.
fn quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if !is_printable(c) => {
                // Everything unprintable is in the basic plane, so four digits always do.
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
