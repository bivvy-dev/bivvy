//! Tests that run bivvy's own audit templates against artifacts that leak something.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use crate::reuse_project::assert_ran;
use crate::template_project::{shells, Reply, TemplateProject, BOTH_MODES, STEP};

struct Audit {
    template: &'static str,
    fields: &'static str,
    tools: &'static [(&'static str, &'static [Reply<'static>])],
    /// Creates an artifact without problems.
    clean: &'static str,
    /// Each adds one problem, and has to be undone by `clean`.
    leaks: &'static [&'static str],
    /// A folder the audit has to search.
    searched: Option<&'static str>,
}

const DOCKER: &[Reply<'static>] = &[
    (
        "version --format {{.Server.Version}}",
        "test ! -f '{outside}unreachable' && echo 28.0.0",
    ),
    (
        "image inspect --format {{.Id}} demo",
        "test -d '{outside}image' && echo sha256:0123",
    ),
    (
        "image inspect --format {{.Id}} demo:dev",
        "echo sha256:0123",
    ),
    ("image inspect --format {{.Id}} 0123", "echo sha256:0123"),
    (
        "create --pull never sha256:0123 audit",
        "touch '{outside}container'; echo c1",
    ),
    (
        "export c1",
        "test ! -f '{outside}broken' && cd '{outside}image' && tar -cf - *",
    ),
    ("rm c1", "rm '{outside}container'"),
    ("image inspect sha256:0123 --format {{.Size}}", "echo 100"),
    (
        "image inspect sha256:0123 --format {{len .RootFS.Layers}}",
        "echo 3",
    ),
];

const AUDITS: [Audit; 11] = [
    Audit {
        template: "node-artifact-audit",
        fields: "",
        tools: &[("node", &[])],
        clean: "rm -rf dist; mkdir dist; echo ok > dist/app.js",
        leaks: &["touch dist/.env", "echo x > dist/app.js.map", "echo API_TOKEN=1 > dist/app.js"],
        searched: Some("dist"),
    },
    Audit {
        template: "rust-artifact-audit",
        fields: "",
        tools: &[("rustc", &[])],
        clean: "rm -rf target; mkdir -p target/release; echo '#!/bin/sh' > target/release/demo",
        leaks: &["touch target/release/.env"],
        searched: Some("target/release"),
    },
    Audit {
        template: "python-artifact-audit",
        fields: "",
        tools: &[(
            "python3",
            &[("-m zipfile -l dist/demo.whl", "cat dist/demo.whl")],
        )],
        clean: "rm -rf dist; mkdir dist; echo 'demo/app.py 2026-01-01 00:00:00 10' > dist/demo.whl",
        leaks: &[
            "touch dist/.env",
            "echo 'demo/.env 2026-01-01 00:00:00 10' > dist/demo.whl",
            "mkdir dist/s; touch dist/s/a; mkdir dist/s/.git; touch dist/s/.git/x; tar -czf dist/demo.tar.gz -C dist s; rm -rf dist/s",
        ],
        searched: Some("dist"),
    },
    Audit {
        template: "dotnet-artifact-audit",
        fields: "",
        tools: &[("dotnet", &[])],
        clean: "rm -rf bin; mkdir -p bin/Release/net8.0/publish; touch bin/Release/net8.0/publish/app.dll",
        leaks: &[
            "touch bin/Release/net8.0/publish/app.pdb",
            "echo '{\"Password\": \"example\"}' > bin/Release/net8.0/publish/appsettings.json",
        ],
        searched: Some("bin/Release/net8.0/publish"),
    },
    Audit {
        template: "elixir-artifact-audit",
        fields: "",
        tools: &[("elixir", &[])],
        clean: "rm -rf _build; mkdir -p _build/prod/rel; echo ok > _build/prod/rel/sys.config",
        leaks: &[
            "touch _build/prod/rel/.env",
            "echo 'password: \"example\"' > _build/prod/rel/runtime.exs",
        ],
        searched: Some("_build/prod/rel"),
    },
    Audit {
        template: "php-artifact-audit",
        fields: "inputs: {deploy_dir: deploy}",
        tools: &[("php", &[])],
        clean: "rm -rf deploy; mkdir -p deploy/public; echo '<?php' > deploy/public/index.php",
        leaks: &[
            "touch deploy/public/.env",
            "echo '<?php phpinfo();' > deploy/public/index.php",
        ],
        searched: Some("deploy"),
    },
    Audit {
        template: "swift-artifact-audit",
        fields: "",
        tools: &[("swift", &[])],
        clean: "rm -rf .build; mkdir -p .build/release; echo '#!/bin/sh' > .build/release/app",
        leaks: &["printf '#!/bin/sh\\npassword=1\\n' > .build/release/app"],
        searched: Some(".build/release"),
    },
    Audit {
        template: "java-artifact-audit",
        fields: "",
        tools: &[
            ("java", &[]),
            ("jar", &[("tf target/app.jar", "cat target/app.jar")]),
            (
                "javap",
                &[("-v -classpath target/app.jar com.App", "echo LineNumberTable")],
            ),
            (
                "unzip",
                &[("-p target/app.jar application.yml", "echo 'password: example'")],
            ),
        ],
        clean: "rm -rf target; mkdir target; echo com/App.class > target/app.jar",
        leaks: &[
            "echo com/App.java >> target/app.jar",
            "echo secrets.properties >> target/app.jar",
            "echo application.yml >> target/app.jar",
        ],
        searched: Some("target"),
    },
    Audit {
        template: "ruby-artifact-audit",
        fields: "",
        tools: &[("ruby", &[])],
        clean: "rm -rf pkg gem; mkdir pkg gem; echo ok > gem/app.rb; tar -czf data.tar.gz -C gem app.rb; tar -cf pkg/demo.gem data.tar.gz; rm data.tar.gz",
        leaks: &[
            "touch gem/.env; tar -czf data.tar.gz -C gem app.rb .env; tar -cf pkg/demo.gem data.tar.gz; rm data.tar.gz",
            "echo x > gem/master.key; tar -czf data.tar.gz -C gem app.rb master.key; tar -cf pkg/demo.gem data.tar.gz; rm data.tar.gz",
        ],
        searched: Some("pkg"),
    },
    Audit {
        template: "go-artifact-audit",
        fields: "",
        tools: &[("go", &[])],
        clean: "rm -rf bin locked; mkdir bin locked; echo '#!/bin/sh' > bin/app; chmod 755 bin/app",
        leaks: &[
            "printf '#!/bin/sh\\napi_key=1\\n' > bin/app",
            "printf '#!/bin/sh\\napi_key=1\\n' > bin/app; chmod 645 bin/app",
        ],
        searched: Some("locked"),
    },
    Audit {
        template: "docker-artifact-audit",
        fields: "inputs: {image_name: demo}",
        tools: &[("docker", DOCKER)],
        clean: "rm -rf '{outside}image' '{outside}broken'; mkdir -p '{outside}image/app' '{outside}image/etc/ssl/certs'; touch '{outside}image/app/main' '{outside}image/etc/ssl/certs/ca.pem'",
        leaks: &[
            "touch '{outside}image/app/.env'",
            "mkdir '{outside}image/app/.git'; touch '{outside}image/app/.git/HEAD'",
            "touch '{outside}image/app/id_rsa'",
            "mkdir '{outside}image/app/dist'; touch '{outside}image/app/dist/app.js.map'",
        ],
        searched: None,
    },
];

const IGNORED: &str = "dist/\ntarget/\nbin/\n_build/\ndeploy/\n.build/\npkg/\ngem/\nlocked/\n";

fn audited(audit: &Audit, case: crate::reuse_project::Case) -> TemplateProject {
    let files = [(".gitignore", IGNORED)];
    TemplateProject::new(case, audit.template, audit.fields, &files, audit.tools)
}

#[test]
fn audit_templates_watch_actual_artifact_or_always_run() {
    for audit in &AUDITS {
        for case in BOTH_MODES {
            println!("{} {case:?}", audit.template);
            let project = audited(audit, case);
            if audit.searched.is_some() {
                assert_ran(&project.run(), STEP, case);
            }

            project.shell(audit.clean);
            assert_ran(&project.run(), STEP, case);
            assert_ran(&project.run(), STEP, case);

            project.shell(audit.leaks[0]);
            let report = project.run();
            assert_eq!(report.step(STEP)["ran"], true);
            assert_eq!(report.exit_code, Some(1), "{}", report.stderr);

            project.shell(audit.clean);
            assert_ran(&project.run(), STEP, case);
        }
    }
}

#[test]
fn audit_templates_find_every_leak_in_every_shell() {
    for audit in &AUDITS {
        for shell in shells() {
            println!("{} {shell}", audit.template);
            let project = audited(audit, BOTH_MODES[0]);
            project.shell(audit.clean);
            let (exit_code, printed) = project.run_as_text(shell);
            assert_eq!(exit_code, Some(0), "{printed}");

            for leak in audit.leaks {
                project.shell(leak);
                let (exit_code, printed) = project.run_as_text(shell);
                assert_eq!(exit_code, Some(1), "{leak}: {printed}");
                assert!(printed.contains("issue(s) found"), "{leak}: {printed}");
                project.shell(audit.clean);
            }
            assert!(!project.project.outside("container").exists());
        }
    }
}

#[test]
fn audit_templates_fail_when_their_search_fails() {
    for audit in &AUDITS {
        for shell in shells() {
            println!("{} {shell}", audit.template);
            let project = audited(audit, BOTH_MODES[0]);
            project.shell(audit.clean);
            let folder = audit
                .searched
                .map(|folder| project.project.root.join(folder));
            match &folder {
                Some(folder) => {
                    fs::set_permissions(folder, fs::Permissions::from_mode(0o000)).unwrap()
                }
                None => project.project.set_flag("broken"),
            }

            let (exit_code, printed) = project.run_as_text(shell);

            if let Some(folder) = &folder {
                fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
            }
            assert_eq!(exit_code, Some(1), "{printed}");
            assert!(!printed.contains("AUDIT PASSED"), "{printed}");
            assert!(!printed.contains("nothing to audit"), "{printed}");
        }
    }
}

fn docker_audit(image: &str) -> TemplateProject {
    let audit = AUDITS.last().unwrap();
    let project = TemplateProject::new(
        BOTH_MODES[0],
        audit.template,
        &format!("inputs: {{image_name: \"{image}\"}}"),
        &[],
        audit.tools,
    );
    project.shell(audit.clean);
    project
}

#[test]
fn docker_audit_uses_exactly_the_local_image_that_was_named() {
    for image in ["demo", "demo:dev", "0123"] {
        let project = docker_audit(image);
        let (exit_code, printed) = project.run_as_text("/bin/bash");
        assert_eq!(exit_code, Some(0), "{image}: {printed}");
        assert!(printed.contains("AUDIT PASSED"), "{image}: {printed}");
    }
}

#[test]
fn docker_audit_fails_without_the_image_or_without_docker() {
    let missing = docker_audit("demo");
    missing.shell("rm -r '{outside}image'");
    let (exit_code, printed) = missing.run_as_text("/bin/bash");
    assert_eq!(exit_code, Some(1), "{printed}");
    assert!(
        printed
            .contains("AUDIT FAILED: image 'demo' is not on this machine. Build or pull it first"),
        "{printed}"
    );

    let unreachable = docker_audit("demo");
    unreachable.project.set_flag("unreachable");
    let (exit_code, printed) = unreachable.run_as_text("/bin/bash");
    assert_eq!(exit_code, Some(1), "{printed}");
    assert!(
        printed.contains("AUDIT FAILED: could not reach Docker"),
        "{printed}"
    );
}
