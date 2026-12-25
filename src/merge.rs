//! Folding documents together: a base plus overlays.
//!
//! The rules are chosen to be predictable rather than clever, because an overlay that
//! surprises you is worse than one that makes you say a little more.

use crate::value::{Map, Value};

/// What a `null` in an overlay means.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Nulls {
    /// Set the member to `null`, which is an ordinary value in tot like any other.
    #[default]
    Set,
    /// Remove the member instead, so an overlay can take something away. It ends up absent
    /// whatever the base had in that place, an object to merge into or not.
    Delete,
}

/// Folds documents together, left to right.
///
/// No documents is the empty object, and one document is itself.
///
/// ```
/// let documents = ["a 1 b 2", "b 3 c 4"].map(|src| tot::parse(src).unwrap());
/// let merged = tot::merge(documents, tot::Nulls::Set);
/// assert_eq!(tot::json::to_string(&merged), r#"{"a":1,"b":3,"c":4}"#);
/// ```
pub fn merge<I: IntoIterator<Item = Value>>(documents: I, nulls: Nulls) -> Value {
    let mut documents = documents.into_iter();
    let mut base = documents
        .next()
        .unwrap_or_else(|| Value::Object(Map::new()));
    for overlay in documents {
        merge_into(&mut base, overlay, nulls);
    }
    base
}

/// Folds one overlay into one base.
///
/// **Two objects merge member by member; anything else is replaced whole.** An array replaces
/// rather than appending: concatenation cannot be undone by a later overlay, so an overlay
/// that could only ever add would be a one-way door. A change of kind replaces for the same
/// reason — there is no sensible way to fold a string into an array, and guessing at one is
/// how these systems become unpredictable.
///
/// Members the base already has keep their position; members only the overlay has are
/// appended in the order the overlay wrote them.
///
/// ```
/// let mut base = tot::parse("listen {host \"::\" port 80} debug false").unwrap();
/// let overlay = tot::parse("listen {port 8080}").unwrap();
///
/// tot::merge_into(&mut base, overlay, tot::Nulls::Set);
/// assert_eq!(
///     tot::format_value(&base),
///     "listen {\n  host \"::\"\n  port 8080\n}\ndebug false\n"
/// );
/// ```
pub fn merge_into(base: &mut Value, overlay: Value, nulls: Nulls) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                // Deleting is a member-level operation, so it lives here rather than in the
                // recursive step — there is nothing for a root `null` to be removed from.
                if nulls == Nulls::Delete && matches!(value, Value::Null) {
                    base.remove(&key);
                    continue;
                }
                match base.get_mut(&key) {
                    Some(slot) => merge_into(slot, value, nulls),
                    None => {
                        base.insert(key, landed(value, nulls));
                    }
                }
            }
        }
        (base, overlay) => *base = landed(overlay, nulls),
    }
}

/// An overlay value on its way to a place with nothing to merge it into.
///
/// Under [`Nulls::Delete`] a `null` member means *this is not here*, and that has to hold
/// whether or not the base had an object in the same place. Otherwise `a {gone null keep 2}`
/// drops `gone` over a base that has an `a` object and writes it out as a literal `null` over
/// one that does not, so what a layer means would depend on what happened to be under it.
/// Stripping here is merging the object into an empty one, which is the same rule applied to
/// the case with no base.
///
/// A value that is itself `null` is left alone: the member-level check above has already taken
/// the ones that delete, and what reaches here is a root, which has nothing to be removed from.
/// Arrays are values, so a `null` inside one is data and stays.
fn landed(value: Value, nulls: Nulls) -> Value {
    match (nulls, value) {
        (Nulls::Delete, Value::Object(members)) => {
            let mut kept = Map::new();
            for (key, member) in members {
                if !matches!(member, Value::Null) {
                    kept.insert(key, landed(member, nulls));
                }
            }
            Value::Object(kept)
        }
        (_, value) => value,
    }
}
