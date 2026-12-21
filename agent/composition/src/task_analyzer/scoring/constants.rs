pub(super) const UNCERTAIN_KEY: &str = "uncertain";
pub(super) const ACTION_NO_ACTION_KEY: &str = "no_action";
pub(super) const ACTION_PAUSE_KEY: &str = "pause";
pub(super) const ACTION_RESUME_KEY: &str = "resume";
pub(super) const ACTION_CANCEL_KEY: &str = "cancel";

pub(super) const MIN_CHOICE_CONFIDENCE: f64 = 0.70;
pub(super) const MIN_EXPLICIT_INSTRUCTION_PROBABILITY: f64 = 0.70;
pub(super) const MIN_STRENGTH_CONFIDENCE: f64 = 0.70;
pub(super) const MIN_STRENGTH_SCORE: f64 = 2.50;
pub(super) const SCORE_TOLERANCE: f64 = 1e-6;

pub(super) const REQUEST_ENVELOPE_BYTES: usize = 64;
pub(super) const QUESTION_ENVELOPE_BYTES: usize = 32;
pub(super) const OPTION_ENVELOPE_BYTES: usize = 8;

pub(super) const TARGET_CHOICE_INSTRUCTIONS: &str =
    "Which goal is addressed? Choose uncertain if unclear.";
pub(super) const TARGET_UNCERTAIN_DESCRIPTION: &str = "No unique target.";
pub(super) const ACTION_CHOICE_INSTRUCTIONS: &str =
    "What does the user explicitly request? Questions require no action.";
pub(super) const ACTION_OPTIONS: [(&str, &str); 5] = [
    (ACTION_NO_ACTION_KEY, "No action was requested."),
    (ACTION_PAUSE_KEY, "Pause the target goal."),
    (ACTION_RESUME_KEY, "Resume the paused goal."),
    (ACTION_CANCEL_KEY, "Cancel the target goal."),
    (UNCERTAIN_KEY, "The action is unclear."),
];
pub(super) const NOUL_INSTRUCTIONS: &str = "Is this an explicit goal instruction?";
pub(super) const NOUL_WHEN_TRUE: &str = "The user asks to pause, resume, or cancel a goal.";
pub(super) const NOUL_WHEN_FALSE: &str = "The user only asks a question or discusses a goal.";
pub(super) const STRENGTH_INSTRUCTIONS: &str =
    "How explicit is the pause, resume or cancellation request?";
pub(super) const STRENGTH_LEVELS: [&str; 4] = [
    "No instruction.",
    "Mention or question.",
    "Ambiguous hint.",
    "Direct and unambiguous instruction.",
];
