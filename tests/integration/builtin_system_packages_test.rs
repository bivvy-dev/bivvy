//! Tests that run bivvy's own templates for system package managers.

use std::fs;

use crate::reuse_project::{assert_ran, assert_reused};
use crate::template_project::{Reply, TemplateProject, BOTH_MODES, STEP};

struct SystemPackages {
    template: &'static str,
    tools: &'static [(&'static str, &'static [Reply<'static>])],
}

const LIST_PACKAGES: &str = "test ! -f '{outside}unreadable' && cat '{outside}packages'";
const INSTALL: &str = "printf 'run\\n' >> '{outside}step.count'; grep -q '^jq ' '{outside}packages' || echo 'jq 1.8' >> '{outside}packages'";

const SYSTEM_PACKAGES: [SystemPackages; 5] = [
    SystemPackages {
        template: "apt-install",
        tools: &[
            ("sudo", &[("apt-get install -y", INSTALL)]),
            ("dpkg-query", &[("-W", LIST_PACKAGES)]),
        ],
    },
    SystemPackages {
        template: "yum-install",
        tools: &[
            ("sudo", &[("yum install -y", INSTALL)]),
            ("rpm", &[("-qa", LIST_PACKAGES)]),
        ],
    },
    SystemPackages {
        template: "pacman-install",
        tools: &[
            ("sudo", &[("pacman -S --noconfirm", INSTALL)]),
            ("pacman", &[("-Q", LIST_PACKAGES)]),
        ],
    },
    SystemPackages {
        template: "choco-install",
        tools: &[(
            "choco",
            &[
                ("install -y", INSTALL),
                ("list --local-only --limit-output", LIST_PACKAGES),
                ("list --limit-output", LIST_PACKAGES),
            ],
        )],
    },
    SystemPackages {
        template: "scoop-install",
        tools: &[("scoop", &[("install", INSTALL), ("list", LIST_PACKAGES)])],
    },
];

#[test]
fn system_package_templates_settle_by_the_third_run() {
    for system in &SYSTEM_PACKAGES {
        for case in BOTH_MODES {
            println!("{} {case:?}", system.template);
            let project = TemplateProject::new(case, system.template, "", &[], system.tools);
            let packages = project.project.outside("packages");
            fs::write(&packages, "curl 8.0\n").unwrap();

            assert_ran(&project.run(), STEP, case);
            assert_ran(&project.run(), STEP, case);
            assert_reused(&project.run(), STEP, case);
            project.edit("src/lib.rs", "pub fn second() {}\n");
            assert_reused(&project.run(), STEP, case);

            fs::write(&packages, "curl 8.1\njq 1.8\n").unwrap();
            assert_ran(&project.run(), STEP, case);
            assert_reused(&project.run(), STEP, case);

            project.project.set_flag("unreadable");
            assert_ran(&project.run(), STEP, case);
            assert_ran(&project.run(), STEP, case);
        }
    }
}

#[test]
fn choco_template_lists_packages_when_local_only_is_refused() {
    let choco: &[Reply<'_>] = &[
        ("install -y", INSTALL),
        (
            "list --local-only --limit-output",
            "echo 'Invalid argument --local-only'; exit 1",
        ),
        ("list --limit-output", LIST_PACKAGES),
    ];
    for case in BOTH_MODES {
        let project = TemplateProject::new(case, "choco-install", "", &[], &[("choco", choco)]);
        fs::write(project.project.outside("packages"), "jq 1.8\n").unwrap();
        assert_ran(&project.run(), STEP, case);
        assert_reused(&project.run(), STEP, case);
    }
}
