//! A question a VS Code window's helper asks before it has a window (SPEC `FR-P8` (3), #1612).
//!
//! The helper stays while its window is open, because the shell watches it. A question shown by the
//! helper itself would stay on the screen and in the Dock as long. So the helper runs this program
//! again with [`ASK_ARG`], writes the question to its input, and reads the answer from its exit
//! code: that process ends with the answer.

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::app::key_problem::KeyProblem;

/// The argument of the process that shows a question.
pub const ASK_ARG: &str = "--ask-question";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Question {
    /// Another program holds the window's port (#1579).
    PortTaken(u16),
    /// This device's key cannot be read (FR-S13).
    Key(KeyProblem),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The question was closed.
    Leave,
    Retry,
    /// Only for [`Question::PortTaken`].
    AnyPort,
}

impl Answer {
    /// Apart from 1 (an error), 2 (bad arguments) and 101 (a panic).
    pub fn exit_code(self) -> i32 {
        match self {
            Answer::Leave => 0,
            Answer::Retry => 10,
            Answer::AnyPort => 11,
        }
    }

    /// The answer an ended process gave; `None` when it ended in another way.
    pub fn from_exit_code(code: Option<i32>) -> Option<Self> {
        [Answer::Leave, Answer::Retry, Answer::AnyPort].into_iter().find(|a| Some(a.exit_code()) == code)
    }
}

/// Whether this process was started to show a question.
pub fn is_asked(args: impl IntoIterator<Item = String>) -> bool {
    args.into_iter().nth(1).as_deref() == Some(ASK_ARG)
}

/// Reads the question a process started with [`ASK_ARG`] shows.
pub fn read_question(mut input: impl Read) -> std::io::Result<Question> {
    let mut text = Vec::new();
    input.read_to_end(&mut text)?;
    Ok(serde_json::from_slice(&text)?)
}

/// Asks in a new process of this program and waits for the answer.
pub fn ask(question: &Question) -> std::io::Result<Answer> {
    let mut command = Command::new(std::env::current_exe()?);
    // The question needs nothing the window's ticket opens.
    command.arg(ASK_ARG).env_remove(crate::app::ide::VSCODE_WINDOW_TICKET_ENV);
    ask_with(command, question)
}

/// [`ask`] in the process `command` starts. It has ended when this returns.
pub fn ask_with(mut command: Command, question: &Question) -> std::io::Result<Answer> {
    let mut child = command.stdin(Stdio::piped()).spawn()?;
    let sent = match child.stdin.take() {
        Some(mut input) => input.write_all(&serde_json::to_vec(question)?),
        None => Ok(()),
    };
    let status = child.wait()?;
    sent?;
    Answer::from_exit_code(status.code()).ok_or_else(|| std::io::Error::other(format!("the question ended with {status}")))
}
