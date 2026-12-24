use super::*;

#[skuld::test]
fn text_matchers_cover_the_whole_string() {
    let check = |matcher: &TextMatcher, matched: &[&str], unmatched: &[&str]| {
        for text in matched {
            assert!(matcher.matches(text), "{matcher:?} {text:?}");
        }
        for text in unmatched {
            assert!(!matcher.matches(text), "{matcher:?} {text:?}");
        }
    };
    let regex = TextMatcher::regex("ss-[0-9a-f]{4}").unwrap();
    check(&regex, &["ss-00ff"], &["xss-00ff", "ss-00ffx", "ss-00ff\n", ""]);
    let alternatives = TextMatcher::regex("a|ab").unwrap();
    check(&alternatives, &["a", "ab"], &["b", "abb"]);
    let multi_line = TextMatcher::regex("(?m)^a$").unwrap();
    check(&multi_line, &["a"], &["a\nb"]);
    // Its comment runs to the end of the pattern, past anything written after it.
    let verbose = TextMatcher::regex("(?x)foo # c").unwrap();
    check(&verbose, &["foo"], &["foo # c", "xfoo", "foox"]);
    // Near the limit of nesting, which what is compiled exceeds.
    let nested = format!("{}a{}", "(".repeat(80), "|b)*".repeat(80));
    check(&TextMatcher::regex(&nested).unwrap(), &["", "ab"], &["c"]);
    let wildcard = TextMatcher::wildcard("a*c").unwrap();
    check(&wildcard, &["ac", "abc", "a/c", "a.c", "a\nc"], &["abcd", "xac", "ab"]);
    check(&TextMatcher::wildcard("a.c").unwrap(), &["a.c"], &["abc"]);
    check(&TextMatcher::wildcard("(a)+[b]").unwrap(), &["(a)+[b]"], &["a", "aab"]);
    check(&TextMatcher::wildcard("*").unwrap(), &["", "x", "a\nb"], &[]);
    check(&TextMatcher::Literal("*".into()), &["*"], &["", "x", "**"]);
}

#[skuld::test]
fn equal_by_kind_and_written_form() {
    assert_eq!(TextMatcher::regex("a.*").unwrap(), TextMatcher::regex("a.*").unwrap());
    assert_ne!(TextMatcher::regex("a.*").unwrap(), TextMatcher::regex("a.+").unwrap());
    assert_ne!(TextMatcher::regex("a").unwrap(), TextMatcher::wildcard("a").unwrap());
    assert_ne!(TextMatcher::regex("a").unwrap(), TextMatcher::Literal("a".into()));
}
