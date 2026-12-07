//! The only test in this binary, so changing the working directory cannot
//! race another test.

use std::cell::RefCell;

use workflow::command::{CommandError, CommandErrorCode};
use workflow::model::WorkflowDefinition;
use workflow::runner::{Connection, View};
use workflow::start::{ObjectiveSource, StartInputs, start};

#[test]
fn a_bare_relative_request_path_is_written_in_the_working_directory_and_submitted() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    std::fs::write(base.join("objective.md"), "Build the unit\n").unwrap();
    std::env::set_current_dir(&base).unwrap();
    let inputs = StartInputs {
        objective: ObjectiveSource::File(base.join("objective.md")),
        definition: None,
        max_effort: None,
    };
    let view = || {
        Ok(View {
            repository: base.clone(),
            definition: WorkflowDefinition::standard(),
            version: 5,
            run: None,
            connection: Connection::Connected,
            notice: None,
            can_control: true,
            deferred: true,
            presets: Vec::new(),
            planning: None,
        })
    };
    let submitted = RefCell::new(None);
    let error = start(
        &base,
        "unit.start.1.json".as_ref(),
        &inputs,
        view,
        |request| {
            submitted.replace(Some(request));
            Err(CommandError::new(
                CommandErrorCode::OutcomeUnknown,
                "reply lost",
            ))
        },
    )
    .unwrap_err();
    assert_eq!(error.code, CommandErrorCode::OutcomeUnknown);
    let saved = std::fs::read(base.join("unit.start.1.json")).unwrap();
    assert_eq!(
        saved,
        serde_json::to_vec(&submitted.into_inner().unwrap()).unwrap()
    );
}
