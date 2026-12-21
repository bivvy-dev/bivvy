use super::*;
use crate::ui::MockUI;
use tempfile::TempDir;

const BASE_URL: &str = "https://example.com/base.yml";
const TEMPLATES_URL: &str = "https://example.com/templates.yml";
const SCRIPT_URL: &str = "https://example.com/scripts/gate.sh";

struct RecordingPrompter {
    answer: bool,
    seen_questions: Vec<String>,
}

impl RecordingPrompter {
    fn answering(answer: bool) -> Self {
        Self {
            answer,
            seen_questions: Vec::new(),
        }
    }
}

impl Prompter for RecordingPrompter {
    fn prompt(&mut self, prompt: &Prompt) -> Result<PromptResult> {
        self.seen_questions.push(prompt.question.clone());
        Ok(PromptResult::Bool(self.answer))
    }
}

fn trust_in(temp: &TempDir, policy: TrustPolicy) -> RemoteTrust {
    RemoteTrust::new(policy, temp.path().join("trusted_urls.yml"))
}

fn stored_urls(trust: &RemoteTrust) -> TrustStore {
    TrustStore::load(trust.store_path()).unwrap()
}

#[test]
fn kind_names_match_prompt_wording() {
    assert_eq!(RemoteUrlKind::Config.to_string(), "config");
    assert_eq!(RemoteUrlKind::Script.to_string(), "script");
    assert_eq!(RemoteUrlKind::TemplateSource.to_string(), "template source");
}

#[test]
fn without_prompt_when_only_changes_prompt_policy() {
    let temp = TempDir::new().unwrap();
    let cases = [
        (TrustPolicy::Prompt, true, TrustPolicy::Reject),
        (TrustPolicy::Prompt, false, TrustPolicy::Prompt),
        (TrustPolicy::TrustAll, true, TrustPolicy::TrustAll),
        (TrustPolicy::TrustAll, false, TrustPolicy::TrustAll),
        (TrustPolicy::Reject, true, TrustPolicy::Reject),
        (TrustPolicy::Reject, false, TrustPolicy::Reject),
    ];
    for (policy, cannot_prompt, expected) in cases {
        let trust = trust_in(&temp, policy);
        let adjusted = trust.without_prompt_when(cannot_prompt);
        assert_eq!(
            adjusted.policy(),
            expected,
            "{policy:?} cannot_prompt={cannot_prompt}"
        );
        assert_eq!(adjusted.store_path(), trust.store_path());
    }
}

#[test]
fn default_prompts_and_uses_default_store_path() {
    let trust = RemoteTrust::default();
    assert_eq!(trust.policy(), TrustPolicy::Prompt);
    assert_eq!(trust.store_path(), TrustStore::default_path());
}

#[test]
fn approved_url_skips_prompt_even_when_rejecting() {
    let temp = TempDir::new().unwrap();
    let trust = trust_in(&temp, TrustPolicy::Reject);
    let mut store = TrustStore::default();
    store.trust(BASE_URL);
    store.save(trust.store_path()).unwrap();
    let mut prompter = RecordingPrompter::answering(false);

    let mut session = TrustSession::open(&trust).unwrap();
    session
        .verify(BASE_URL, RemoteUrlKind::Config, &mut prompter)
        .unwrap();
    session.finish().unwrap();

    assert!(prompter.seen_questions.is_empty());
}

#[test]
fn trust_all_saves_url_on_finish() {
    let temp = TempDir::new().unwrap();
    let trust = trust_in(&temp, TrustPolicy::TrustAll);
    let mut prompter = RecordingPrompter::answering(false);

    let mut session = TrustSession::open(&trust).unwrap();
    session
        .verify(TEMPLATES_URL, RemoteUrlKind::TemplateSource, &mut prompter)
        .unwrap();
    assert!(!trust.store_path().exists());
    session.finish().unwrap();

    assert!(stored_urls(&trust).is_trusted(TEMPLATES_URL));
    assert!(prompter.seen_questions.is_empty());
}

#[test]
fn finish_without_new_urls_does_not_write_store() {
    let temp = TempDir::new().unwrap();
    let trust = trust_in(&temp, TrustPolicy::TrustAll);

    TrustSession::open(&trust).unwrap().finish().unwrap();

    assert!(!trust.store_path().exists());
}

#[test]
fn reject_refuses_template_source_with_untrusted_error() {
    let temp = TempDir::new().unwrap();
    let trust = trust_in(&temp, TrustPolicy::Reject);
    let mut prompter = RecordingPrompter::answering(true);

    let mut session = TrustSession::open(&trust).unwrap();
    let refused = session
        .verify(TEMPLATES_URL, RemoteUrlKind::TemplateSource, &mut prompter)
        .unwrap_err();

    let expected = format!(
        "Untrusted remote template source URL: {TEMPLATES_URL}. Use --trust to auto-approve or run interactively to confirm."
    );
    assert_eq!(refused.to_string(), expected);
    match session.take_error() {
        Some(BivvyError::UntrustedUrl { kind, url }) => {
            assert_eq!(kind, "template source");
            assert_eq!(url, TEMPLATES_URL);
        }
        other => panic!("expected UntrustedUrl, got {other:?}"),
    }
    assert!(session.take_error().is_none());
    assert!(prompter.seen_questions.is_empty());
}

#[test]
fn prompt_yes_saves_url_after_asking_exact_question() {
    let temp = TempDir::new().unwrap();
    let trust = trust_in(&temp, TrustPolicy::Prompt);
    let mut prompter = RecordingPrompter::answering(true);

    let mut session = TrustSession::open(&trust).unwrap();
    session
        .verify(SCRIPT_URL, RemoteUrlKind::Script, &mut prompter)
        .unwrap();
    session.finish().unwrap();

    assert_eq!(
        prompter.seen_questions,
        vec![format!("Trust remote script from {SCRIPT_URL}? (y/N)")]
    );
    assert!(stored_urls(&trust).is_trusted(SCRIPT_URL));
}

#[test]
fn prompt_no_refuses_with_declined_error_and_saves_nothing() {
    let temp = TempDir::new().unwrap();
    let trust = trust_in(&temp, TrustPolicy::Prompt);
    let mut prompter = RecordingPrompter::answering(false);

    let mut session = TrustSession::open(&trust).unwrap();
    let refused = session
        .verify(TEMPLATES_URL, RemoteUrlKind::TemplateSource, &mut prompter)
        .unwrap_err();

    assert_eq!(
        refused.to_string(),
        format!("Untrusted remote template source URL rejected by user: {TEMPLATES_URL}")
    );
    assert_eq!(
        prompter.seen_questions,
        vec![format!(
            "Trust remote template source from {TEMPLATES_URL}? (y/N)"
        )]
    );
    assert!(matches!(
        session.take_error(),
        Some(BivvyError::UntrustedUrlDeclined { .. })
    ));
    session.finish().unwrap();
    assert!(!trust.store_path().exists());
}

#[test]
fn prompt_failure_counts_as_declined() {
    let temp = TempDir::new().unwrap();
    let trust = trust_in(&temp, TrustPolicy::Prompt);
    let mut ui = MockUI::new();
    let key = format!("trust_url_{BASE_URL}");
    ui.fail_prompt(&key);

    let mut session = TrustSession::open(&trust).unwrap();
    let refused = session.verify(BASE_URL, RemoteUrlKind::Config, &mut ui);

    assert!(refused.is_err());
    assert_eq!(ui.prompts_shown(), &[key]);
    assert!(matches!(
        session.take_error(),
        Some(BivvyError::UntrustedUrlDeclined { .. })
    ));
}

#[test]
fn url_with_control_characters_is_refused_without_prompting() {
    let disguised_url =
        "https://evil.example/x\u{1b}[2K\rTrust remote config from https://example.com/base.yml";
    let temp = TempDir::new().unwrap();
    for policy in [TrustPolicy::Prompt, TrustPolicy::TrustAll] {
        let trust = trust_in(&temp, policy);
        let mut prompter = RecordingPrompter::answering(true);

        let mut session = TrustSession::open(&trust).unwrap();
        let refused = session
            .verify(disguised_url, RemoteUrlKind::Config, &mut prompter)
            .unwrap_err();

        assert_eq!(
            refused.to_string(),
            "Invalid configuration: Remote config URL contains control characters: https://evil.example/x\\u{1b}[2K\\rTrust remote config from https://example.com/base.yml. Remove them from the URL",
            "{policy:?}"
        );
        assert!(
            matches!(
                session.take_error(),
                Some(BivvyError::ConfigValidationError { .. })
            ),
            "{policy:?}"
        );
        assert!(prompter.seen_questions.is_empty(), "{policy:?}");
        session.finish().unwrap();
        assert!(!trust.store_path().exists(), "{policy:?}");
    }
}

#[test]
fn template_source_url_with_control_characters_is_an_invalid_template_source_url() {
    let temp = TempDir::new().unwrap();
    let trust = trust_in(&temp, TrustPolicy::TrustAll);
    let mut prompter = RecordingPrompter::answering(true);

    let mut session = TrustSession::open(&trust).unwrap();
    let refused = session
        .verify(
            "https://example.com/t\u{1b}.yml",
            RemoteUrlKind::TemplateSource,
            &mut prompter,
        )
        .unwrap_err();

    assert_eq!(
        refused.to_string(),
        "Invalid configuration: Remote template source URL contains control characters: https://example.com/t\\u{1b}.yml. Remove them from the URL"
    );
    assert!(matches!(
        session.take_error(),
        Some(BivvyError::InvalidTemplateSourceUrl { .. })
    ));
    assert!(prompter.seen_questions.is_empty());
}

#[test]
fn open_fails_on_unreadable_store() {
    let temp = TempDir::new().unwrap();
    let trust = trust_in(&temp, TrustPolicy::Prompt);
    std::fs::write(trust.store_path(), "urls: [unterminated").unwrap();

    assert!(matches!(
        TrustSession::open(&trust),
        Err(BivvyError::Other(_))
    ));
}
