//! Tests that a project folder that was removed and created again starts over.

use std::fs;

use crate::reuse_project::{
    assert_ran, assert_ran_because, assert_reused, assert_satisfied, one_step, ReuseProject,
    ALL_CASES, FOLDER_CASES, LOCK, LOCK_CHANGED, NO_RESULT, TREE_CASES,
};

const INSTALL: &str =
    "command: \"{count:install}; mkdir -p node_modules && touch node_modules/ok\"";

fn published(case: crate::reuse_project::Case, fields: &str) -> ReuseProject {
    let project = ReuseProject::new(case, "", &one_step("install", fields));
    project.edit(LOCK, "{}");
    project.git(&["add", LOCK]);
    project.git(&["commit", "-m", "Add lock file"]);
    project.publish();
    project
}

#[test]
fn clone_at_the_same_path_does_not_reuse_a_pass_in_folder_mode() {
    for case in FOLDER_CASES {
        let project = published(case, INSTALL);
        assert_ran(&project.run(&[]), "install", case);
        assert_reused(&project.run(&[]), "install", case);

        project.clone_again();

        assert_ran_because(
            &project.run(&[]),
            "install",
            "the step has not run in this folder",
            case,
        );
        assert!(project.root.join("node_modules/ok").exists(), "{case:?}");
        assert_reused(&project.run(&[]), "install", case);
    }
}

#[test]
fn clone_at_the_same_path_shares_a_pass_in_tree_mode() {
    for case in TREE_CASES {
        let project = published(case, INSTALL);
        assert_ran(&project.run(&[]), "install", case);

        project.clone_again();

        assert_reused(&project.run(&[]), "install", case);
        assert_eq!(project.count("install"), 1, "{case:?}");
    }
}

#[test]
fn recreated_folder_has_no_change_baseline() {
    for case in ALL_CASES {
        for baseline in ["each_run", "first_run"] {
            let fields =
                format!("{INSTALL}\ncheck: {{type: change, target: {LOCK}, baseline: {baseline}}}");
            let project = published(case, &fields);
            assert_ran(&project.run(&[]), "install", case);
            assert_satisfied(&project.run(&[]), "install", case);

            project.clone_again();
            project.edit("src/lib.rs", "pub fn second() {}\n");

            println!("{baseline}");
            assert_ran_because(&project.run(&[]), "install", NO_RESULT, case);
            assert_satisfied(&project.run(&[]), "install", case);
            project.edit(LOCK, "{\"name\": \"demo\"}");
            assert_ran_because(&project.run(&[]), "install", LOCK_CHANGED, case);
        }
    }
}

#[test]
fn forced_failure_in_a_recreated_folder_does_not_bring_an_old_baseline_back() {
    for case in ALL_CASES {
        let fields = format!(
            "command: \"{{count:install}}; test ! -f '{{outside}}fail'\"\ncheck: {{type: change, target: {LOCK}}}"
        );
        let project = published(case, &fields);
        assert_ran(&project.run(&[]), "install", case);
        project.clone_again();
        project.edit("src/lib.rs", "pub fn second() {}\n");

        project.set_flag("fail");
        let failed = project.run(&["--force", "install"]);
        assert_eq!(failed.exit_code, Some(1), "{case:?}");
        project.clear_flag("fail");
        project.edit("src/lib.rs", "pub fn third() {}\n");

        assert_ran(&project.run(&[]), "install", case);
        assert_satisfied(&project.run(&[]), "install", case);
    }
}

#[test]
fn recreated_folder_keeps_named_snapshots() {
    for case in ALL_CASES {
        let fields = format!(
            "{INSTALL}\ncheck: {{type: change, target: {LOCK}, baseline_snapshot: before}}"
        );
        let project = published(case, &fields);
        let (exit_code, printed) = project.bivvy(&["snapshot", "before"]);
        assert_eq!(exit_code, Some(0), "{printed}");
        assert_satisfied(&project.run(&[]), "install", case);

        project.clone_again();

        assert_satisfied(&project.run(&[]), "install", case);
        project.edit(LOCK, "{\"name\": \"demo\"}");
        assert_ran_because(&project.run(&[]), "install", LOCK_CHANGED, case);
    }
}

fn forget_which_folder_saved_the_baselines(project: &ReuseProject) {
    let mut forgotten = 0;
    for entry in fs::read_dir(project.state_file("snapshots")).unwrap() {
        let file = entry.unwrap().path();
        if file.extension().is_none_or(|extension| extension != "yml") {
            continue;
        }
        let mut saved: serde_yaml::Value =
            serde_yaml::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        for (_, baseline) in saved["baselines"].as_mapping_mut().unwrap() {
            baseline
                .as_mapping_mut()
                .unwrap()
                .remove("worktree_instance")
                .expect("the folder that saved it");
            forgotten += 1;
        }
        fs::write(&file, serde_yaml::to_string(&saved).unwrap()).unwrap();
    }
    assert!(forgotten > 0);
}

#[test]
fn baselines_of_earlier_versions_count_only_for_the_folder_that_saved_them() {
    for case in ALL_CASES {
        for baseline in ["each_run", "first_run"] {
            let fields =
                format!("{INSTALL}\ncheck: {{type: change, target: {LOCK}, baseline: {baseline}}}");
            let project = published(case, &fields);
            assert_ran(&project.run(&[]), "install", case);
            forget_which_folder_saved_the_baselines(&project);
            project.edit("src/lib.rs", "pub fn second() {}\n");
            assert_satisfied(&project.run(&[]), "install", case);

            project.clone_again();
            project.edit("src/lib.rs", "pub fn third() {}\n");

            assert_ran_because(&project.run(&[]), "install", NO_RESULT, case);
        }
    }
}
