//! Requirement detection and gap checking.
//!
//! This module provides tools for detecting whether system-level
//! prerequisites (programming languages, databases, tools) are
//! installed and accessible, and for offering to install missing ones.
//!
//! # Modules
//!
//! - [`checker`] - Gap checker for requirement evaluation
//! - `docker_access` - Tells a Docker daemon that refuses the user from one that is not there
//! - [`install_command`] - Finds the command that installs a tool
//! - [`install_environment`] - Runs install commands in the project that needs the tool
//! - [`installer`] - Offers to install missing requirements
//! - [`prerequisite`] - Why a requirement is not available, in words for the user
//! - [`probe`] - Environment probe for discovering version managers and tools
//! - `project_version` - Finds the version of a language that a project asks for
//! - [`registry`] - Requirement definitions and registry
//! - [`status`] - Requirement status types for gap detection results
//! - `tool_install` - Installs a missing tool and the tools it needs
//! - `version_manager` - Finds the version manager that installs a language

pub mod checker;
mod docker_access;
pub mod install_command;
pub mod install_environment;
pub mod installer;
pub mod prerequisite;
pub mod probe;
mod project_version;
pub mod registry;
pub mod status;
mod tool_install;
mod version_manager;
