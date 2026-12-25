//! YAML converter tests. Only runs with `--features yaml`.
#![cfg(feature = "yaml")]

use tot::yaml;

#[test]
fn a_document_round_trips() {
    let value =
        tot::parse("name \"svc\" ports [80 443] tls true timeout 1.5 retries null").unwrap();
    let text = yaml::to_string(&value).unwrap();
    assert_eq!(yaml::from_str(&text).unwrap(), value);
}

#[test]
fn aliases_resolve_and_inline() {
    let value = yaml::from_str("defaults: &d\n  port: 8080\nserver: *d\n").unwrap();
    assert_eq!(
        value,
        tot::parse("defaults {port 8080} server {port 8080}").unwrap()
    );
}

#[test]
fn a_non_string_key_is_refused() {
    let error = yaml::from_str("1: one").unwrap_err();
    assert!(
        error.message.contains("tot keys are always strings"),
        "{error:?}"
    );
}

#[test]
fn a_tag_is_refused() {
    let error = yaml::from_str("a: !custom 1").unwrap_err();
    assert!(
        error
            .message
            .contains("tot has no equivalent for the YAML tag"),
        "{error:?}"
    );
}

#[test]
fn a_refusal_names_the_path_the_way_a_path_spells_it() {
    // The converters share one speller so that a refusal can be handed straight to `tot get`.
    // A key holding a dot or a space is where a bare `.` join would name something that does
    // not exist, so the refusal is provoked under exactly those keys.
    let error = yaml::from_str("\"com.example\":\n  \"log level\": !custom 1\n").unwrap_err();
    let (path, _) = error
        .message
        .split_once(": ")
        .expect("a refusal names its path first");
    assert_eq!(path, "\"com.example\".\"log level\"");
    tot::Path::parse(path).expect("and names it in a form `tot get` accepts");
}

#[test]
fn a_multi_document_stream_is_refused() {
    assert!(yaml::from_str("a: 1\n---\nb: 2\n").is_err());
}

#[test]
fn an_integer_that_needs_u64_survives() {
    let value = yaml::from_str("n: 18446744073709551615\n").unwrap();
    assert_eq!(value, tot::parse("n 18446744073709551615").unwrap());
}

#[test]
fn an_integer_wider_than_64_bits_is_refused_on_the_way_out() {
    let value = tot::parse("n 670390396497129854978701249910389023").unwrap();
    let error = yaml::to_string(&value).unwrap_err();
    assert!(
        error
            .message
            .contains("does not fit in a 64-bit YAML integer"),
        "{error:?}"
    );
}

#[test]
fn integers_and_floats_stay_distinct() {
    let value = yaml::from_str("one: 1.0\ntwo: 2\n").unwrap();
    assert_eq!(value, tot::parse("one 1.0 two 2").unwrap());
}

#[test]
fn non_finite_floats_are_refused() {
    // YAML spells them `.inf` and `.nan`; tot has no way to write either, so reading one
    // is a refusal that names where it was.
    let error = yaml::from_str("a: .inf\n").unwrap_err();
    assert_eq!(error.message, "a: tot cannot write the float `inf`");
    let error = yaml::from_str("a: .nan\n").unwrap_err();
    assert_eq!(error.message, "a: tot cannot write the float `NaN`");
}

// --- writing: a string stays a string -------------------------------------------------------------

/// Writes one string as the value of `s` and returns how it was spelled.
fn spelled(text: &str) -> String {
    let mut map = tot::Map::new();
    map.insert("s".to_string(), tot::Value::String(text.to_string()));
    let yaml = yaml::to_string(&tot::Value::Object(map)).unwrap();
    yaml.strip_prefix("s: ")
        .and_then(|rest| rest.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("unexpected shape: {yaml:?}"))
        .to_string()
}

/// YAML 1.1 reads each of these, unquoted, as something other than a string: a boolean, a
/// null, an integer, a float, a date, a merge. YAML 1.2 reads most of them as strings, and an
/// emitter that only knows 1.2 leaves them bare — for the 1.1 readers that are most of what is
/// out there to turn `country "NO"` into `false`.
#[test]
fn a_string_another_yaml_would_retype_is_quoted() {
    for text in [
        "yes",
        "no",
        "on",
        "off",
        "y",
        "n",
        "Y",
        "N",
        "NO",
        "Yes",
        "On",
        "OFF",
        "true",
        "True",
        "FALSE",
        "null",
        "Null",
        "~",
        "",
        "1",
        "-1",
        "1.5",
        "1e3",
        "1_000",
        "0x1F",
        "0o14",
        "012",
        "1:30",
        "2024-01-01",
        ".inf",
        ".NaN",
        "-.inf",
        "<<",
        "=",
        "+1",
        "- a",
        "a: b",
        "a #b",
        " lead",
        "trail ",
        "a:",
        "#x",
        "@x",
        "*x",
        "&x",
        "!x",
        "%x",
        "?x",
        "|",
        ">",
        "[a]",
        "{a}",
        "a, b",
        "it's",
        "say \"hi\"",
        "back\\slash",
        "tab\there",
    ] {
        let written = spelled(text);
        assert!(
            written.starts_with('"') && written.ends_with('"'),
            "`{text}` was written as {written}"
        );
    }
}

/// The other half: quoting everything would be correct and unreadable. What nothing could
/// mistake stays bare, keys included.
#[test]
fn an_unmistakable_string_is_left_bare() {
    for text in [
        "svc",
        "hello world",
        "https://example.com/x",
        "registry.example/app:1.2",
        "/usr/local/bin",
        "user@example.com",
        "snake_case",
        "kebab-case",
        "café",
        "yesterday",
        "nothing",
        "one",
    ] {
        assert_eq!(spelled(text), text);
    }

    let value = tot::parse(r#"plain 1  "with space" 2  "on" 3  "1" 4  "a.b" 5"#).unwrap();
    assert_eq!(
        yaml::to_string(&value).unwrap(),
        "plain: 1\nwith space: 2\n\"on\": 3\n\"1\": 4\na.b: 5\n"
    );
}

/// Whatever the spelling, it has to come back as the string that went in.
#[test]
fn every_string_survives_the_round_trip() {
    let long = "k".repeat(2000);
    let texts = [
        "yes",
        "NO",
        "",
        " ",
        "a\nb",
        "a\nb\n",
        "a\n\n\n",
        "\n",
        "\n\n",
        "\na",
        " a\nb",
        "a \nb",
        "a\n b\n\tc",
        "a\n\nb",
        "a\r\nb",
        "tab\tand\u{1}control",
        "nel\u{85}ls\u{2028}ps\u{2029}bom\u{feff}del\u{7f}",
        "emoji 🎉 and \u{10ffff}",
        "quote \" backslash \\ slash /",
        "#!/bin/sh\nset -e\n\nif true; then\n  echo \"hi\"   # trailing\nfi\n",
        "key: value\n- item\n",
        "--- \n...",
        long.as_str(),
    ];
    for text in texts {
        // As a value, as a key, as an element, and as the whole document.
        let mut map = tot::Map::new();
        map.insert("value".to_string(), tot::Value::String(text.to_string()));
        map.insert(
            "list".to_string(),
            tot::Value::Array(vec![
                tot::Value::String(text.to_string()),
                tot::Value::Array(vec![tot::Value::String(text.to_string())]),
            ]),
        );
        if text != "value" && text != "list" {
            map.insert(text.to_string(), tot::Value::Bool(true));
        }
        for value in [
            tot::Value::Object(map),
            tot::Value::String(text.to_string()),
        ] {
            let written = yaml::to_string(&value).unwrap();
            let back = yaml::from_str(&written)
                .unwrap_or_else(|e| panic!("{text:?} was written as\n{written}\nwhich is {e}"));
            assert_eq!(back, value, "{text:?} was written as\n{written}");
        }
    }
}

/// The layout is the ordinary one: a block per collection, a sequence at its key's own
/// indentation, and a string with lines in it written as lines. The keys `y` and `n` are
/// quoted because YAML 1.1 reads them bare as `true` and `false`, keys or not.
#[test]
fn a_document_is_laid_out_the_usual_way() {
    let value = tot::parse(
        r#"
name "svc"
port 8080
ratio 0.5
flag true
nothing null
empty_o {}
empty_a []
tags ["a" "b"]
nested { x 1 y [2 3] deep { z { w "v" } } }
objs [{a 1 b 2} {c 3} {} [] [1 [2 3] [[4]]] null "s" {m {n 1}} {l [1]}]
motd "hello\n\n  indented\nworld"
trail "a\nb\n"
keep "a\n\n\n"
last 1
"#,
    )
    .unwrap();

    let expected = "\
name: svc
port: 8080
ratio: 0.5
flag: true
nothing: null
empty_o: {}
empty_a: []
tags:
- a
- b
nested:
  x: 1
  \"y\":
  - 2
  - 3
  deep:
    z:
      w: v
objs:
- a: 1
  b: 2
- c: 3
- {}
- []
- - 1
  - - 2
    - 3
  - - - 4
- null
- s
- m:
    \"n\": 1
- l:
  - 1
motd: |-
  hello

    indented
  world
trail: |
  a
  b
keep: |+
  a


last: 1
";
    let written = yaml::to_string(&value).unwrap();
    assert_eq!(written, expected);
    assert_eq!(yaml::from_str(&written).unwrap(), value);
}

/// YAML 1.1 calls something a float only when it has a `.` and a signed exponent, so the short
/// spelling of a large one arrives there as a string.
#[test]
fn a_float_with_an_exponent_is_one_to_every_yaml() {
    let value = tot::parse("big 1e300 small 1.5e-7 plain 2.50 whole 3.").unwrap();
    let written = yaml::to_string(&value).unwrap();
    assert_eq!(
        written,
        "big: 1.0e+300\nsmall: 1.5e-7\nplain: 2.5\nwhole: 3.0\n"
    );
    assert_eq!(
        yaml::from_str(&written).unwrap(),
        tot::parse("big 1e300 small 1.5e-7 plain 2.5 whole 3.0").unwrap()
    );
}

/// A refusal on the way out names where the value was, and costs nothing when there is none.
#[test]
fn a_refusal_on_the_way_out_names_the_path() {
    let value = tot::parse(r#"a { "b.c" [1 {n 670390396497129854978701249910389023}] }"#).unwrap();
    let error = yaml::to_string(&value).unwrap_err();
    assert!(error.message.starts_with(r#"a."b.c"[1].n: "#), "{error:?}");
}

// --- reading: merge keys ----------------------------------------------------------------------

/// `<<: *base` is the other half of the alias idiom. Resolving the alias and leaving the `<<`
/// behind made a member called `<<`, which is a document no YAML tool would agree with.
#[test]
fn merge_keys_are_applied() {
    let value =
        yaml::from_str("base: &base\n  a: 1\n  b: 2\nderived:\n  <<: *base\n  b: 3\n  c: 4\n")
            .unwrap();
    assert_eq!(
        tot::json::to_string(&value),
        r#"{"base":{"a":1,"b":2},"derived":{"b":3,"c":4,"a":1}}"#
    );

    // A list of them, earlier ones winning, as YAML has it.
    let value =
        yaml::from_str("x: &x {a: 1}\ny: &y {a: 2, b: 2}\nz:\n  <<: [*x, *y]\n  c: 3\n").unwrap();
    assert_eq!(
        tot::json::to_string(value.get("z").unwrap()),
        r#"{"c":3,"a":1,"b":2}"#
    );

    // Something that cannot be merged is refused rather than kept under that name.
    assert!(yaml::from_str("a:\n  <<: 1\n").is_err());
}
