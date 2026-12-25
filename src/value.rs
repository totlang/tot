use std::collections::HashMap;
use std::fmt;
use std::fmt::Write as _;

/// A tot value. JSON's data model, with JSON's single number type split into integers and
/// floats — a number is a float if it has a `.` or an exponent, and an integer otherwise.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `null`
    Null,
    /// `true` or `false`
    Bool(bool),
    /// A number with no `.` and no exponent: `42`, `-7`.
    Integer(Integer),
    /// A number with a `.` or an exponent: `1.5`, `1.`, `.1`, `6e23`.
    Float(Float),
    /// A string.
    String(String),
    /// An ordered list of values.
    Array(Vec<Value>),
    /// An insertion-ordered map of string keys to values.
    Object(Map),
}

impl Value {
    /// The string contents, if this is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// The boolean, if this is one.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The integer, if this is one. A float is not an integer even if it is integral:
    /// `1.0` is a [`Value::Float`].
    pub fn as_integer(&self) -> Option<&Integer> {
        match self {
            Value::Integer(i) => Some(i),
            _ => None,
        }
    }

    /// The float, if this is one.
    pub fn as_float(&self) -> Option<&Float> {
        match self {
            Value::Float(f) => Some(f),
            _ => None,
        }
    }

    /// The numeric value of either number variant, for callers that don't care which it is.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Integer(i) => Some(i.as_f64()),
            Value::Float(f) => Some(f.as_f64()),
            _ => None,
        }
    }

    /// The elements, if this is an array.
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The elements, if this is an array, for changing them in place.
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The members, if this is an object.
    pub fn as_object(&self) -> Option<&Map> {
        match self {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    /// The members, if this is an object, for changing them in place.
    pub fn as_object_mut(&mut self) -> Option<&mut Map> {
        match self {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    /// Look up a member, if this is an object.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_object()?.get(key)
    }

    /// Look up a member for replacement, if this is an object.
    ///
    /// Chains, so a nested member can be reached and rewritten:
    ///
    /// ```
    /// let mut config = tot::parse("listen {port 8080}").unwrap();
    /// *config.get_mut("listen").unwrap().get_mut("port").unwrap() =
    ///     tot::Value::Integer(tot::Integer::from_i64(9090));
    /// assert_eq!(tot::format_value(&config), "listen {\n  port 9090\n}\n");
    /// ```
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.as_object_mut()?.get_mut(key)
    }
}

/// How many collections deep `value` goes: 0 for a scalar, 1 for an empty array or object.
///
/// This is the number of brackets the deepest part of it needs when it is written somewhere
/// other than the root, which is what the parser's depth limit counts. Everything that puts a
/// value inside another one — `set`, a template build, the serializer — asks this, so that a
/// document tot writes is one tot can read back.
///
/// A loop rather than a recursion because its whole purpose is to meet a value that is too
/// deep before anything recursive does.
pub(crate) fn nesting(value: &Value) -> usize {
    // Most values asked about are scalars, which should not cost a work list.
    if !matches!(value, Value::Array(_) | Value::Object(_)) {
        return 0;
    }
    let mut deepest = 0;
    let mut pending = vec![(value, 0usize)];
    while let Some((value, depth)) = pending.pop() {
        match value {
            Value::Array(items) => {
                deepest = deepest.max(depth + 1);
                pending.extend(items.iter().map(|item| (item, depth + 1)));
            }
            Value::Object(map) => {
                deepest = deepest.max(depth + 1);
                pending.extend(map.iter().map(|(_, member)| (member, depth + 1)));
            }
            _ => {}
        }
    }
    deepest
}

/// An integer, stored as its original lexeme.
///
/// Keeping the text means values outside `i64` — `u64` snowflake ids, bignums that arrived in
/// a JSON file — survive a round trip instead of being clamped or silently turned into floats.
/// Integer lexemes are canonical (leading zeros are a parse error), so equality is also value
/// equality, apart from `-0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Integer(Lexeme);

impl Integer {
    pub(crate) fn from_lexeme(lexeme: &str) -> Self {
        Integer(Lexeme::new(lexeme))
    }

    /// Build from a machine integer.
    pub fn from_i64(value: i64) -> Self {
        Integer(Lexeme::new(&value.to_string()))
    }

    /// Build from an unsigned machine integer, including values above `i64::MAX`.
    pub fn from_u64(value: u64) -> Self {
        Integer(Lexeme::new(&value.to_string()))
    }

    /// Build from a wide machine integer.
    pub fn from_i128(value: i128) -> Self {
        Integer(Lexeme::new(&value.to_string()))
    }

    /// Build from a wide unsigned machine integer.
    pub fn from_u128(value: u128) -> Self {
        Integer(Lexeme::new(&value.to_string()))
    }

    /// The integer exactly as it was written.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The value as an `i64`, if it fits.
    pub fn as_i64(&self) -> Option<i64> {
        self.as_str().parse().ok()
    }

    /// The value as a `u64`, if it fits and is non-negative.
    pub fn as_u64(&self) -> Option<u64> {
        self.as_str().parse().ok()
    }

    /// The value as an `i128`, if it fits.
    pub fn as_i128(&self) -> Option<i128> {
        self.as_str().parse().ok()
    }

    /// The value as a `u128`, if it fits and is non-negative.
    pub fn as_u128(&self) -> Option<u128> {
        self.as_str().parse().ok()
    }

    /// The value as an `f64`, which may lose precision and saturates to an infinity for a
    /// lexeme wider than a float can hold.
    pub fn as_f64(&self) -> f64 {
        // Every construction path produces `-?[0-9]+`, which always parses.
        self.as_str()
            .parse()
            .expect("an integer lexeme is always numeric")
    }
}

impl fmt::Display for Integer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A float, stored as its original lexeme.
///
/// Equality is lexical, so `1.0`, `1.00`, and `1e0` are three different `Float`s even though
/// they denote the same number. Compare [`as_f64`](Float::as_f64) for value equality.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Float(Lexeme);

impl Float {
    pub(crate) fn from_lexeme(lexeme: &str) -> Self {
        Float(Lexeme::new(lexeme))
    }

    /// Build from a machine float. Returns `None` for infinities and NaN, which tot has no
    /// way to write.
    ///
    /// The spelling is the shortest one that reads back as the same float, with an exponent
    /// once the number is far enough from 1 to want one: `1e300`, not a `1` followed by three
    /// hundred zeros. `{:?}` is what chooses that, and it always writes a `.` or an exponent,
    /// so `1.0f64` cannot come out as the integer `1`. `{}` does neither.
    ///
    /// ```
    /// assert_eq!(tot::Float::from_f64(1.0).unwrap().as_str(), "1.0");
    /// assert_eq!(tot::Float::from_f64(1e300).unwrap().as_str(), "1e300");
    /// ```
    pub fn from_f64(value: f64) -> Option<Self> {
        value
            .is_finite()
            .then(|| Float(Lexeme::new(&format!("{value:?}"))))
    }

    /// Build from a single-precision float. Returns `None` for infinities and NaN.
    ///
    /// Goes through the `f32`'s own shortest spelling, so `0.1f32` stays `0.1` rather than
    /// becoming the `0.10000000149011612` that widening it to `f64` would produce.
    pub fn from_f32(value: f32) -> Option<Self> {
        value
            .is_finite()
            .then(|| Float(Lexeme::new(&format!("{value:?}"))))
    }

    /// The float exactly as it was written, which may be a form JSON does not accept
    /// (`1.`, `.1`). [`Display`](std::fmt::Display) gives the normalized form.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The value as an `f64`, which is always finite: the parser rejects a lexeme that
    /// overflows one, and the constructors refuse a non-finite value.
    pub fn as_f64(&self) -> f64 {
        self.as_str()
            .parse()
            .expect("a float lexeme always denotes a finite float")
    }
}

/// Normalizes the two tot-only forms into valid JSON: `1.` becomes `1.0` and `.1` becomes
/// `0.1`. Every other lexeme is already valid JSON and is written verbatim.
impl fmt::Display for Float {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self.as_str();
        let Some(dot) = s.find('.') else {
            return f.write_str(s); // exponent-only form, e.g. `6e23`
        };
        let (head, tail) = (&s[..dot], &s[dot + 1..]);
        f.write_str(head)?;
        if !head.ends_with(|c: char| c.is_ascii_digit()) {
            f.write_str("0")?;
        }
        f.write_str(".")?;
        if !tail.starts_with(|c: char| c.is_ascii_digit()) {
            f.write_str("0")?;
        }
        f.write_str(tail)
    }
}

/// The text of a number, held in place when it is short — which a number nearly always is.
///
/// A number keeps its spelling, and as a `String` that was an allocation for every number in
/// a document. This is the size of a `String` and allocates only for a lexeme too long to sit
/// inside it: a bignum, or a float written out to more digits than a float holds.
#[derive(Clone, PartialEq, Eq)]
enum Lexeme {
    /// The length, then the bytes, with zeros after them so that equal texts compare equal.
    Inline(u8, [u8; Lexeme::INLINE]),
    Heap(Box<str>),
}

impl Lexeme {
    /// What fits beside the length and the tag in the three words a `String` takes.
    const INLINE: usize = 22;

    fn new(text: &str) -> Self {
        if text.len() <= Self::INLINE {
            let mut bytes = [0; Self::INLINE];
            bytes[..text.len()].copy_from_slice(text.as_bytes());
            Lexeme::Inline(text.len() as u8, bytes)
        } else {
            Lexeme::Heap(text.into())
        }
    }

    fn as_str(&self) -> &str {
        match self {
            Lexeme::Inline(len, bytes) => {
                std::str::from_utf8(&bytes[..usize::from(*len)]).expect("copied from a str")
            }
            Lexeme::Heap(text) => text,
        }
    }
}

/// As the text, so that an [`Integer`] still debug-prints as `Integer("42")`.
impl fmt::Debug for Lexeme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// An insertion-ordered map with unique keys.
///
/// Key order is preserved so that documents round-trip in the order they were written.
#[derive(Debug, Clone, Default)]
pub struct Map {
    entries: Vec<(String, Value)>,
    /// Where each key sits in `entries`, once there are enough members to want it.
    ///
    /// Most objects in a config file have a handful of members. Scanning those is faster than
    /// hashing the key, and without an index the object is one allocation holding each key
    /// once. An index is built the first time a map outgrows [`SCANNED_MEMBERS`], so a large
    /// object is still looked up in constant time, and it is boxed so that every small map
    /// — and with it every [`Value`] — is not made the size of an empty hash table.
    #[expect(
        clippy::box_collection,
        reason = "the box is what keeps a map without an index small"
    )]
    index: Option<Box<HashMap<String, usize>>>,
}

/// How many members a [`Map`] holds before it keeps an index of them.
const SCANNED_MEMBERS: usize = 12;

impl Map {
    /// An empty map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of members.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no members.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Where `key` is in `entries`.
    fn position(&self, key: &str) -> Option<usize> {
        match &self.index {
            Some(index) => index.get(key).copied(),
            None => self.entries.iter().position(|(name, _)| name == key),
        }
    }

    /// Whether `key` is present.
    pub fn contains_key(&self, key: &str) -> bool {
        self.position(key).is_some()
    }

    /// The value for `key`, if present.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.position(key).map(|i| &self.entries[i].1)
    }

    /// The value for `key`, for changing it in place.
    ///
    /// This is how an existing member is rewritten: [`insert`](Map::insert) refuses a key that
    /// is already here, because a duplicate is a parse error in the language and last-wins is
    /// not a rule tot has.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        let i = self.position(key)?;
        Some(&mut self.entries[i].1)
    }

    /// Removes a member, returning its value. Later members keep their order.
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let i = self.position(key)?;
        let (_, value) = self.entries.remove(i);
        if let Some(index) = &mut self.index {
            index.remove(key);
            // Everything after the hole shifted down by one.
            for slot in index.values_mut() {
                if *slot > i {
                    *slot -= 1;
                }
            }
        }
        Some(value)
    }

    /// Members in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Members in insertion order, as a slice. serde's `MapAccess` asks for a key and its
    /// value in two calls, so the deserializer needs to index rather than iterate.
    #[cfg(feature = "serde")]
    pub(crate) fn entries(&self) -> &[(String, Value)] {
        &self.entries
    }

    /// Keys in insertion order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }

    /// Appends a member. Returns `false` without modifying the map if `key` is already
    /// present — duplicate keys are a parse error in tot, so the caller reports it.
    pub fn insert(&mut self, key: String, value: Value) -> bool {
        if self.contains_key(&key) {
            return false;
        }
        self.push_unique(key, value);
        true
    }

    /// Appends a member whose key the caller has already found to be absent.
    ///
    /// The parser looks before it builds the member, because a duplicate has to be reported
    /// with the key it still holds, and should not then pay for a second look here.
    pub(crate) fn push_unique(&mut self, key: String, value: Value) {
        let at = self.entries.len();
        match &mut self.index {
            Some(index) => {
                index.insert(key.clone(), at);
            }
            None if at >= SCANNED_MEMBERS => {
                let mut index: HashMap<String, usize> = self
                    .entries
                    .iter()
                    .enumerate()
                    .map(|(i, (name, _))| (name.clone(), i))
                    .collect();
                index.insert(key.clone(), at);
                self.index = Some(Box::new(index));
            }
            None => {}
        }
        self.entries.push((key, value));
    }
}

/// Members in insertion order, by value, for a caller that is taking the map apart.
impl IntoIterator for Map {
    type Item = (String, Value);
    type IntoIter = std::vec::IntoIter<(String, Value)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

/// Order-sensitive: two maps with the same members in a different order are not equal.
impl PartialEq for Map {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

/// Writes the contents of a string with escapes applied, without the surrounding quotes.
/// tot's escapes are JSON's, so both emitters share this.
///
/// Everything that needs an escape is a single ASCII byte, so the text between two of them is
/// copied in one piece rather than a character at a time. Most strings have none, and are one
/// copy.
pub(crate) fn write_escaped(out: &mut String, s: &str) {
    // Where the text not yet written begins.
    let mut run = 0;
    for (i, b) in s.bytes().enumerate() {
        if b >= 0x20 && b != b'"' && b != b'\\' {
            continue;
        }
        out.push_str(&s[run..i]);
        run = i + 1;
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            b => {
                let _ = write!(out, "\\u{b:04x}");
            }
        }
    }
    out.push_str(&s[run..]);
}
