use super::*;

#[test]
fn only_antigravity_is_refused_and_only_while_off() {
    for kind in [SessionKind::Claude, SessionKind::Codex, SessionKind::Shell] {
        assert!(!blocks(false, kind) && !blocks(true, kind), "{kind:?}");
    }
    assert!(blocks(false, SessionKind::Antigravity));
    assert!(!blocks(true, SessionKind::Antigravity));
}

/// The reason names the setting and the way to turn it on, in plain words.
#[test]
fn the_refusal_says_what_is_off_and_how_to_turn_it_on() {
    for text in [REFUSAL, ON_BY_OWNER] {
        assert!(text.contains("antigravity-messaging") && text.contains("muster config antigravity-messaging on"), "{text}");
        assert!(text.contains("outside Muster"), "{text}");
        for word in ["points", "nothing", " no "] {
            assert!(!text.contains(word), "{word}: {text}");
        }
    }
    assert!(REFUSAL.contains("type into an Antigravity tab"), "the owner's own typing still works");
}
