//! Built-in lint rules.
//!
//! This module contains all the built-in validation rules that come with Bivvy.

pub mod app_name;
pub mod change_check_settings;
pub mod check_fields;
pub mod circular_dependency;
pub mod dead_environment;
pub mod deprecated_fields;
pub mod interpolation_syntax;
pub mod local_config_overrides_secret;
pub mod presence_kind;
pub mod remote_sources;
pub mod required_fields;
pub mod requires_passed;
pub mod rerun_window_format;
pub mod run_slots;
pub mod secret_without_handler;
pub mod self_dependency;
pub mod state_settings;
pub mod step_name_collision;
pub mod template_inputs;
pub mod template_overrides;
pub mod timeout_format;
pub mod undefined_dependency;
pub mod undefined_template;
pub mod undefined_workflow_force;
pub mod unknown_included_workflow;
pub mod unused_step;
pub mod unused_template_source;
pub mod valid_environments;
pub mod valid_requires;
pub mod workflow_cycle;
pub mod workflow_references_template;
pub mod workflow_shape_shorthand;
pub mod workflow_singular_typo;

pub use app_name::AppNameRule;
pub use change_check_settings::ChangeCheckSettingsRule;
pub use check_fields::CheckFieldsMutualExclusivityRule;
pub use circular_dependency::CircularDependencyRule;
pub use dead_environment::DeadEnvironmentRule;
pub use deprecated_fields::DeprecatedFieldsRule;
pub use interpolation_syntax::InterpolationSyntaxErrorRule;
pub use local_config_overrides_secret::LocalConfigOverridesSecretRule;
pub use presence_kind::PresenceKindRule;
pub use remote_sources::RemoteSourceRule;
pub use required_fields::RequiredFieldsRule;
pub use requires_passed::RequiresPassedRule;
pub use rerun_window_format::RerunWindowFormatRule;
pub use run_slots::RunSlotsRule;
pub use secret_without_handler::SecretWithoutHandlerRule;
pub use self_dependency::SelfDependencyRule;
pub use state_settings::StateSettingsRule;
pub use step_name_collision::StepNameCollisionRule;
pub use template_inputs::TemplateInputsRule;
pub use template_overrides::{TemplateCommandOverrideRule, UnusedTemplateCheckRule};
pub use timeout_format::TimeoutFormatRule;
pub use undefined_dependency::UndefinedDependencyRule;
pub use undefined_template::UndefinedTemplateRule;
pub use undefined_workflow_force::UndefinedWorkflowForceRule;
pub use unknown_included_workflow::UnknownIncludedWorkflowRule;
pub use unused_step::UnusedStepRule;
pub use unused_template_source::UnusedTemplateSourceRule;
pub use valid_environments::{
    CustomEnvironmentShadowsBuiltinRule, EnvironmentCircularDependencyRule,
    EnvironmentDefaultWorkflowMissingRule, RedundantEnvNullRule, RedundantEnvironmentOverrideRule,
    UnknownEnvironmentInOnlyRule, UnknownEnvironmentInStepRule, UnreachableEnvironmentOverrideRule,
};
pub use valid_requires::{
    CircularRequirementDepRule, InstallTemplateMissingRule, ServiceRequirementWithoutHintRule,
    UnknownRequirementRule, UnusableInstallTemplateRule, UnusedInstallCommandRule,
};
pub use workflow_cycle::WorkflowCycleRule;
pub use workflow_references_template::WorkflowReferencesTemplateNotStepRule;
pub use workflow_shape_shorthand::WorkflowShapeShorthandRule;
pub use workflow_singular_typo::WorkflowSingularTypoRule;
