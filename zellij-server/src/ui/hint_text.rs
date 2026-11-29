pub enum HintLevel {
    Plain,
    Emphasis,
    Error,
    Success,
}

pub struct HintSegment {
    pub text: String,
    pub level: HintLevel,
}

impl HintSegment {
    fn plain(text: &str) -> Self {
        HintSegment {
            text: text.to_string(),
            level: HintLevel::Plain,
        }
    }
    fn emphasis(text: &str) -> Self {
        HintSegment {
            text: text.to_string(),
            level: HintLevel::Emphasis,
        }
    }
    fn error(text: &str) -> Self {
        HintSegment {
            text: text.to_string(),
            level: HintLevel::Error,
        }
    }
    fn success(text: &str) -> Self {
        HintSegment {
            text: text.to_string(),
            level: HintLevel::Success,
        }
    }
}

#[derive(Copy, Clone)]
pub enum HintExitStatus {
    Code(i32),
    Exited,
}

pub fn rerun_segments(is_first_run: bool) -> Vec<HintSegment> {
    vec![
        HintSegment::plain(if is_first_run { " <" } else { "<" }),
        HintSegment::emphasis("ENTER"),
        HintSegment::plain(">"),
        HintSegment::plain(if is_first_run { " run, " } else { " re-run, " }),
        HintSegment::plain("<"),
        HintSegment::emphasis("ESC"),
        HintSegment::plain(">"),
        HintSegment::plain(" drop to shell, "),
        HintSegment::plain("<"),
        HintSegment::emphasis("Ctrl-c"),
        HintSegment::plain(">"),
        HintSegment::plain(" exit "),
    ]
}

pub fn exit_code_segments(exit_status: HintExitStatus) -> Vec<HintSegment> {
    match exit_status {
        HintExitStatus::Code(exit_code) => {
            let exit_code_text = format!("{}", exit_code);
            let exit_code_segment = if exit_code == 0 {
                HintSegment::success(&exit_code_text)
            } else {
                HintSegment::error(&exit_code_text)
            };
            vec![
                HintSegment::plain(" [ "),
                HintSegment::plain("EXIT CODE: "),
                exit_code_segment,
                HintSegment::plain(" ] "),
            ]
        },
        HintExitStatus::Exited => vec![
            HintSegment::plain(" [ "),
            HintSegment::error("EXITED"),
            HintSegment::plain(" ] "),
        ],
    }
}
