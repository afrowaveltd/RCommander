//! Shared typed configuration contract (POL.0c.2 / SG.1–SG.2).
//!
//! One registry over the existing settings owners serves ordinary Settings, the Setup Guide,
//! the CLI and authorized agents. It never stores a second configuration: reads and writes go
//! through `rc_core::config::Settings` and its owning types. Secrets are never readable here;
//! the wallet step reports only availability and points at the native wallet dialog.
//!
//! The contract supports:
//! - stable category/step IDs, levels, destinations and goal aliases;
//! - inspect current/effective values, prerequisites and dependents;
//! - validate a typed value;
//! - prepare a reviewed proposal with derived changes and warnings (no writes);
//! - apply against a matching baseline revision, verify the result and revert supported changes;
//! - durable, non-secret setup progress (schema version, last step, skipped/completed IDs).

use rc_core::config::{Fonts, Settings};
use rc_core::providers::{ProviderKind, default_localmaxxer_executable};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How much detail the Guide shows. Independent from who performs the work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigLevel {
    #[default]
    Simple,
    Advanced,
    Full,
}

impl ConfigLevel {
    pub const ALL: [ConfigLevel; 3] = [
        ConfigLevel::Simple,
        ConfigLevel::Advanced,
        ConfigLevel::Full,
    ];

    pub fn allows(self, required: ConfigLevel) -> bool {
        let rank = |level: ConfigLevel| match level {
            ConfigLevel::Simple => 0,
            ConfigLevel::Advanced => 1,
            ConfigLevel::Full => 2,
        };
        rank(self) >= rank(required)
    }

    pub fn label_key(self) -> &'static str {
        match self {
            ConfigLevel::Simple => "setup.level.simple",
            ConfigLevel::Advanced => "setup.level.advanced",
            ConfigLevel::Full => "setup.level.full",
        }
    }
}

/// Who carries out a reviewed step. Neither axis changes permissions or provider quality.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistanceMode {
    #[default]
    Manual,
    Assist,
    Delegate,
}

impl AssistanceMode {
    pub const ALL: [AssistanceMode; 3] = [
        AssistanceMode::Manual,
        AssistanceMode::Assist,
        AssistanceMode::Delegate,
    ];

    pub fn label_key(self) -> &'static str {
        match self {
            AssistanceMode::Manual => "setup.assist.manual",
            AssistanceMode::Assist => "setup.assist.assist",
            AssistanceMode::Delegate => "setup.assist.delegate",
        }
    }
}

/// Where a step's real GUI control lives. `OptionsTab` uses the existing localization key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigDestination {
    OptionsTab(&'static str),
    SetupGuide(&'static str),
    Native(&'static str),
}

impl ConfigDestination {
    pub fn code(self) -> &'static str {
        match self {
            ConfigDestination::OptionsTab(key) => key,
            ConfigDestination::SetupGuide(step) => step,
            ConfigDestination::Native(action) => action,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigScope {
    User,
    Machine,
    Project,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConfigValueKind {
    Text,
    Bool,
    Number { min: f64, max: f64 },
    Choice(&'static [&'static str]),
    FontStyle,
    ActionOnly,
    SecretStatus,
}

/// Typed value exchanged through the contract. Secrets are never represented here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigValue {
    Text { value: String },
    Bool { value: bool },
    Number { value: f64 },
    Choice { value: String },
    FontStyle { family: String, size: Option<f32> },
    SecretStatus { configured: bool, unlocked: bool },
    ActionOnly,
}

impl ConfigValue {
    pub fn text(value: impl Into<String>) -> Self {
        ConfigValue::Text {
            value: value.into(),
        }
    }
    pub fn bool(value: bool) -> Self {
        ConfigValue::Bool { value }
    }
    pub fn number(value: f64) -> Self {
        ConfigValue::Number { value }
    }
    pub fn choice(value: impl Into<String>) -> Self {
        ConfigValue::Choice {
            value: value.into(),
        }
    }
    pub fn font(family: impl Into<String>, size: Option<f32>) -> Self {
        ConfigValue::FontStyle {
            family: family.into(),
            size,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            ConfigValue::Bool { value } => Some(*value),
            _ => None,
        }
    }
    pub fn as_number(&self) -> Option<f64> {
        match self {
            ConfigValue::Number { value } => Some(*value),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            ConfigValue::Text { value } | ConfigValue::Choice { value } => Some(value),
            ConfigValue::FontStyle { family, .. } => Some(family),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepTarget {
    None,
    Connection,
    Model,
}

/// Stable description of one setting or action.
#[derive(Clone, Copy, Debug)]
pub struct SettingDescriptor {
    pub id: &'static str,
    pub category: &'static str,
    pub subcategory: &'static str,
    pub title_key: &'static str,
    pub help_key: &'static str,
    pub goal_aliases: &'static [&'static str],
    pub level: ConfigLevel,
    pub owner: &'static str,
    pub scope: ConfigScope,
    pub kind: ConfigValueKind,
    pub target: StepTarget,
    pub default_source: ValueSource,
    pub prerequisites: &'static [&'static str],
    pub dependents: &'static [&'static str],
    pub destination: ConfigDestination,
    pub manual_only: bool,
    pub agent_access: bool,
    pub automated: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ConfigCategory {
    pub id: &'static str,
    pub title_key: &'static str,
    pub description_key: &'static str,
    pub order: u8,
}

pub const CATEGORIES: &[ConfigCategory] = &[
    ConfigCategory {
        id: "language",
        title_key: "setup.cat.language",
        description_key: "setup.cat.language.help",
        order: 1,
    },
    ConfigCategory {
        id: "appearance",
        title_key: "setup.cat.appearance",
        description_key: "setup.cat.appearance.help",
        order: 2,
    },
    ConfigCategory {
        id: "ai",
        title_key: "setup.cat.ai",
        description_key: "setup.cat.ai.help",
        order: 3,
    },
    ConfigCategory {
        id: "files",
        title_key: "setup.cat.files",
        description_key: "setup.cat.files.help",
        order: 4,
    },
    ConfigCategory {
        id: "network",
        title_key: "setup.cat.network",
        description_key: "setup.cat.network.help",
        order: 5,
    },
    ConfigCategory {
        id: "wallet",
        title_key: "setup.cat.wallet",
        description_key: "setup.cat.wallet.help",
        order: 6,
    },
    ConfigCategory {
        id: "agents",
        title_key: "setup.cat.agents",
        description_key: "setup.cat.agents.help",
        order: 7,
    },
    ConfigCategory {
        id: "system",
        title_key: "setup.cat.system",
        description_key: "setup.cat.system.help",
        order: 8,
    },
];

const LIGHT_DARK: &[&str] = &["light", "dark", "high-contrast"];
const LANGUAGES: &[&str] = &["en", "cs", "ar"];
const PROXY_CHOICES: &[&str] = &["system", "environment", "direct", "manual"];

pub const STEPS: &[SettingDescriptor] = &[
    SettingDescriptor {
        id: "language.ui",
        category: "language",
        subcategory: "language.interface",
        title_key: "setup.step.language",
        help_key: "setup.step.language.help",
        goal_aliases: &[
            "language", "jazyk", "řeč", "لغة", "arabic", "czech", "english", "rtl",
        ],
        level: ConfigLevel::Simple,
        owner: "settings.language",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Choice(LANGUAGES),
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[
            "appearance.fonts.ai.text",
            "appearance.fonts.ai.code",
            "appearance.fonts.ai.activity",
        ],
        destination: ConfigDestination::OptionsTab("dialog.config.language"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "appearance.theme",
        category: "appearance",
        subcategory: "appearance.theme",
        title_key: "setup.step.theme",
        help_key: "setup.step.theme.help",
        goal_aliases: &[
            "dark", "light", "theme", "contrast", "vzhled", "motiv", "kontrast", "مظهر",
        ],
        level: ConfigLevel::Simple,
        owner: "settings.colors.theme",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Choice(LIGHT_DARK),
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.colors"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "appearance.colors",
        category: "appearance",
        subcategory: "appearance.theme",
        title_key: "setup.step.colors",
        help_key: "setup.step.colors.help",
        goal_aliases: &["colors", "palette", "barvy", "ألوان"],
        level: ConfigLevel::Full,
        owner: "settings.colors",
        scope: ConfigScope::User,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.colors"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "appearance.fonts.general",
        category: "appearance",
        subcategory: "appearance.fonts",
        title_key: "setup.step.fonts.general",
        help_key: "setup.step.fonts.general.help",
        goal_aliases: &["font", "file font", "písmo", "font souborů", "خط"],
        level: ConfigLevel::Advanced,
        owner: "settings.fonts",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Choice(&[]),
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &["appearance.fonts.ai.text"],
        destination: ConfigDestination::OptionsTab("dialog.config.fonts"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "appearance.fonts.ai.text",
        category: "appearance",
        subcategory: "appearance.fonts",
        title_key: "setup.step.fonts.ai.text",
        help_key: "setup.step.fonts.ai.text.help",
        goal_aliases: &[
            "ai font",
            "chat font",
            "larger chat",
            "make replies larger",
            "make chat easier to read",
            "help me with this setting",
            "větší písmo chatu",
            "ai písmo",
            "خط الدردشة",
        ],
        level: ConfigLevel::Simple,
        owner: "settings.fonts.ai",
        scope: ConfigScope::User,
        kind: ConfigValueKind::FontStyle,
        target: StepTarget::None,
        default_source: ValueSource::Inherited,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.fonts"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "appearance.fonts.ai.code",
        category: "appearance",
        subcategory: "appearance.fonts",
        title_key: "setup.step.fonts.ai.code",
        help_key: "setup.step.fonts.ai.code.help",
        goal_aliases: &["ai code font", "code font chat", "kódové písmo", "خط الكود"],
        level: ConfigLevel::Advanced,
        owner: "settings.fonts.ai",
        scope: ConfigScope::User,
        kind: ConfigValueKind::FontStyle,
        target: StepTarget::None,
        default_source: ValueSource::Inherited,
        prerequisites: &[],
        dependents: &["appearance.fonts.ai.activity"],
        destination: ConfigDestination::OptionsTab("dialog.config.fonts"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "appearance.fonts.ai.activity",
        category: "appearance",
        subcategory: "appearance.fonts",
        title_key: "setup.step.fonts.ai.activity",
        help_key: "setup.step.fonts.ai.activity.help",
        goal_aliases: &[
            "activity font",
            "technical text",
            "technický text",
            "خط النشاط",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.fonts.ai",
        scope: ConfigScope::User,
        kind: ConfigValueKind::FontStyle,
        target: StepTarget::None,
        default_source: ValueSource::Inherited,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.fonts"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "display.file-panel",
        category: "files",
        subcategory: "files.panels",
        title_key: "setup.step.file_panel",
        help_key: "setup.step.file_panel.help",
        goal_aliases: &[
            "file list size",
            "file panel font",
            "velikost souborů",
            "حجم الملفات",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.display",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Number {
            min: 8.0,
            max: 28.0,
        },
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.display"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "files.editor",
        category: "files",
        subcategory: "files.editor",
        title_key: "setup.step.editor",
        help_key: "setup.step.editor.help",
        goal_aliases: &["editor", "editor font", "editor písmo", "محرر"],
        level: ConfigLevel::Advanced,
        owner: "settings.editor",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Number {
            min: 8.0,
            max: 28.0,
        },
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.editor"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "files.packer",
        category: "files",
        subcategory: "files.archives",
        title_key: "setup.step.packer",
        help_key: "setup.step.packer.help",
        goal_aliases: &["archive compression", "packer", "archiv", "ضغط"],
        level: ConfigLevel::Advanced,
        owner: "settings.packer",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Number { min: 0.0, max: 9.0 },
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.packer"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "network.proxy",
        category: "network",
        subcategory: "network.proxy",
        title_key: "setup.step.proxy",
        help_key: "setup.step.proxy.help",
        goal_aliases: &["proxy", "network", "síť", "proxy server", "وكيل"],
        level: ConfigLevel::Advanced,
        owner: "settings.proxy",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Choice(PROXY_CHOICES),
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &["ai.connections", "network.github"],
        destination: ConfigDestination::OptionsTab("dialog.config.proxy"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "network.ftp",
        category: "network",
        subcategory: "network.ftp",
        title_key: "setup.step.ftp",
        help_key: "setup.step.ftp.help",
        goal_aliases: &["ftp passive", "ftp", "přenos souborů", "نقل"],
        level: ConfigLevel::Full,
        owner: "settings.ftp",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Bool,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.ftp"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "network.github",
        category: "network",
        subcategory: "network.accounts",
        title_key: "setup.step.github",
        help_key: "setup.step.github.help",
        goal_aliases: &["github", "token", "account", "účet", "حساب"],
        level: ConfigLevel::Advanced,
        owner: "settings.github",
        scope: ConfigScope::User,
        kind: ConfigValueKind::SecretStatus,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &["agents.plugins"],
        destination: ConfigDestination::OptionsTab("dialog.config.github"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "ai.connections",
        category: "ai",
        subcategory: "ai.providers",
        title_key: "setup.step.ai.connections",
        help_key: "setup.step.ai.connections.help",
        goal_aliases: &[
            "local ai",
            "install ai",
            "provider",
            "ollama",
            "strata",
            "localmaxxer",
            "ai připojení",
            "lokální ai",
            "ذكاء اصطناعي",
        ],
        level: ConfigLevel::Simple,
        owner: "settings.agent.model_catalog",
        scope: ConfigScope::User,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &["language.ui"],
        dependents: &["ai.localmaxxer", "ai.routing.default", "ai.diagnostics"],
        destination: ConfigDestination::OptionsTab("dialog.config.models"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "ai.connection.enabled",
        category: "ai",
        subcategory: "ai.providers",
        title_key: "setup.step.ai.connection.enabled",
        help_key: "setup.step.ai.connection.enabled.help",
        goal_aliases: &[
            "disable provider",
            "turn off provider",
            "vypnout providera",
            "تعطيل",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.agent.model_catalog.connections",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Bool,
        target: StepTarget::Connection,
        default_source: ValueSource::Owner,
        prerequisites: &["ai.connections"],
        dependents: &["ai.routing.default", "agents.defaults"],
        destination: ConfigDestination::OptionsTab("dialog.config.models"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "ai.connection.url",
        category: "ai",
        subcategory: "ai.providers",
        title_key: "setup.step.ai.connection.url",
        help_key: "setup.step.ai.connection.url.help",
        goal_aliases: &[
            "endpoint",
            "base url",
            "url",
            "server address",
            "adresa",
            "endpoint oprava",
            "عنوان",
            "رابط",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.agent.model_catalog.connections",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Text,
        target: StepTarget::Connection,
        default_source: ValueSource::Owner,
        prerequisites: &["ai.connections"],
        dependents: &[
            "ai.connection.enabled",
            "ai.routing.default",
            "ai.diagnostics",
        ],
        destination: ConfigDestination::SetupGuide("ai.providers"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "ai.connection.executable",
        category: "ai",
        subcategory: "ai.localmaxxer",
        title_key: "setup.step.ai.connection.executable",
        help_key: "setup.step.ai.connection.executable.help",
        goal_aliases: &[
            "executable",
            "program",
            "binary",
            "engine path",
            "spustitelný soubor",
            "program cesta",
            "ملف تنفيذي",
            "مسار",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.agent.model_catalog.connections",
        scope: ConfigScope::Machine,
        kind: ConfigValueKind::Text,
        target: StepTarget::Connection,
        default_source: ValueSource::Owner,
        prerequisites: &["ai.connections"],
        dependents: &["ai.connection.enabled", "ai.diagnostics"],
        destination: ConfigDestination::SetupGuide("ai.localmaxxer"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "ai.connection.models_dir",
        category: "ai",
        subcategory: "ai.localmaxxer",
        title_key: "setup.step.ai.connection.models_dir",
        help_key: "setup.step.ai.connection.models_dir.help",
        goal_aliases: &[
            "models directory",
            "model folder",
            "models path",
            "adresář modelů",
            "cesta modelů",
            "مجلد النماذج",
            "مسار النماذج",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.agent.model_catalog.connections",
        scope: ConfigScope::Machine,
        kind: ConfigValueKind::Text,
        target: StepTarget::Connection,
        default_source: ValueSource::Owner,
        prerequisites: &["ai.connections"],
        dependents: &["ai.connection.enabled", "ai.diagnostics"],
        destination: ConfigDestination::SetupGuide("ai.localmaxxer"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "ai.model.manual_id",
        category: "ai",
        subcategory: "ai.models",
        title_key: "setup.step.ai.model.manual_id",
        help_key: "setup.step.ai.model.manual_id.help",
        goal_aliases: &[
            "manual model",
            "model id",
            "model identifier",
            "enter model",
            "ruční model",
            "identifikátor modelu",
            "معرّف النموذج",
            "نموذج يدوي",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.agent.model_catalog.models",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Text,
        target: StepTarget::Model,
        default_source: ValueSource::Owner,
        prerequisites: &["ai.connections"],
        dependents: &["ai.routing.default", "ai.diagnostics"],
        destination: ConfigDestination::SetupGuide("ai.providers"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "ai.localmaxxer",
        category: "ai",
        subcategory: "ai.localmaxxer",
        title_key: "setup.step.ai.localmaxxer",
        help_key: "setup.step.ai.localmaxxer.help",
        goal_aliases: &[
            "localmaxxer",
            "qwen",
            "lmx-engine",
            "local model",
            "lokální model",
            "qwen model",
        ],
        level: ConfigLevel::Simple,
        owner: "settings.agent.model_catalog + rc_llm::localmaxxer",
        scope: ConfigScope::Machine,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &["ai.connections"],
        dependents: &["ai.routing.default", "ai.diagnostics"],
        destination: ConfigDestination::SetupGuide("ai.localmaxxer"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "ai.model.context",
        category: "ai",
        subcategory: "ai.models",
        title_key: "setup.step.ai.context",
        help_key: "setup.step.ai.context.help",
        goal_aliases: &[
            "context",
            "context window",
            "kontext",
            "okno kontextu",
            "سياق",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.agent.model_catalog.models",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Number {
            min: 512.0,
            max: 2_097_152.0,
        },
        target: StepTarget::Model,
        default_source: ValueSource::Inherited,
        prerequisites: &["ai.connections"],
        dependents: &["ai.routing.default", "agents.defaults"],
        destination: ConfigDestination::SetupGuide("ai.model.context"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "ai.model.add",
        category: "ai",
        subcategory: "ai.providers",
        title_key: "setup.step.ai.model.add",
        help_key: "setup.step.ai.model.add.help",
        goal_aliases: &[
            "add model",
            "manual model",
            "model id",
            "enter model",
            "ruční model",
            "přidat model",
            "إضافة نموذج",
            "معرّف النموذج",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.agent.model_catalog",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Text,
        target: StepTarget::Connection,
        default_source: ValueSource::Owner,
        prerequisites: &["ai.connections"],
        dependents: &["ai.routing.default", "ai.diagnostics"],
        destination: ConfigDestination::SetupGuide("ai.providers"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "ai.routing.default",
        category: "ai",
        subcategory: "ai.chat",
        title_key: "setup.step.ai.routing",
        help_key: "setup.step.ai.routing.help",
        goal_aliases: &[
            "default model",
            "chat model",
            "routing",
            "výchozí model",
            "النموذج الافتراضي",
        ],
        level: ConfigLevel::Advanced,
        owner: "settings.agent.model_catalog.routes",
        scope: ConfigScope::User,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &["ai.connections"],
        dependents: &["agents.defaults"],
        destination: ConfigDestination::OptionsTab("dialog.config.models"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "ai.diagnostics",
        category: "ai",
        subcategory: "ai.diagnostics",
        title_key: "setup.step.ai.diagnostics",
        help_key: "setup.step.ai.diagnostics.help",
        goal_aliases: &[
            "diagnose ai",
            "repair ai",
            "test connection",
            "diagnostika",
            "oprava",
            "تشخيص",
        ],
        level: ConfigLevel::Simple,
        owner: "rc_runtime::configuration + diagnostics service",
        scope: ConfigScope::Machine,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &["ai.connections"],
        dependents: &[],
        destination: ConfigDestination::SetupGuide("ai.diagnostics"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
    SettingDescriptor {
        id: "agents.defaults",
        category: "agents",
        subcategory: "agents.defaults",
        title_key: "setup.step.agents.defaults",
        help_key: "setup.step.agents.defaults.help",
        goal_aliases: &["agent model", "agent", "model agenta", "وكيل"],
        level: ConfigLevel::Advanced,
        owner: "settings.agent",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Text,
        target: StepTarget::None,
        default_source: ValueSource::Owner,
        prerequisites: &["ai.connections"],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.agent"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "agents.prompts",
        category: "agents",
        subcategory: "agents.prompts",
        title_key: "setup.step.prompts",
        help_key: "setup.step.prompts.help",
        goal_aliases: &["prompt", "soul", "personality", "osobnost", "شخصية"],
        level: ConfigLevel::Full,
        owner: "settings.prompts + SOUL store",
        scope: ConfigScope::User,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.prompts"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "agents.plugins",
        category: "agents",
        subcategory: "agents.extensions",
        title_key: "setup.step.plugins",
        help_key: "setup.step.plugins.help",
        goal_aliases: &["plugin", "extension", "doplněk", "إضافة"],
        level: ConfigLevel::Full,
        owner: "settings.plugins",
        scope: ConfigScope::User,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.plugins"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "agents.mcp",
        category: "agents",
        subcategory: "agents.extensions",
        title_key: "setup.step.mcp",
        help_key: "setup.step.mcp.help",
        goal_aliases: &["mcp", "server", "tool", "nástroj", "خادم"],
        level: ConfigLevel::Full,
        owner: "settings.agent.clients + mcp_servers",
        scope: ConfigScope::User,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.mcp"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "wallet.page",
        category: "wallet",
        subcategory: "wallet.access",
        title_key: "setup.step.wallet_page",
        help_key: "setup.step.wallet_page.help",
        goal_aliases: &["wallet management", "credentials", "klíčenka", "محفظة"],
        level: ConfigLevel::Advanced,
        owner: "crate::wallet (native dialog)",
        scope: ConfigScope::User,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &["wallet.credentials"],
        destination: ConfigDestination::OptionsTab("dialog.config.wallet"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "wallet.credentials",
        category: "wallet",
        subcategory: "wallet.access",
        title_key: "setup.step.wallet",
        help_key: "setup.step.wallet.help",
        goal_aliases: &["wallet", "credential", "key", "klíčenka", "heslo", "محفظة"],
        level: ConfigLevel::Simple,
        owner: "crate::wallet (native dialog)",
        scope: ConfigScope::User,
        kind: ConfigValueKind::SecretStatus,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &["network.github", "ai.diagnostics"],
        destination: ConfigDestination::Native("wallet"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "security.policy",
        category: "wallet",
        subcategory: "wallet.security",
        title_key: "setup.step.security",
        help_key: "setup.step.security.help",
        goal_aliases: &[
            "security",
            "approval",
            "confirmation",
            "zabezpečení",
            "أمان",
        ],
        level: ConfigLevel::Full,
        owner: "settings.agent",
        scope: ConfigScope::User,
        kind: ConfigValueKind::Bool,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.security"),
        manual_only: false,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "system.shortcuts",
        category: "system",
        subcategory: "system.keyboard",
        title_key: "setup.step.shortcuts",
        help_key: "setup.step.shortcuts.help",
        goal_aliases: &["shortcut", "keyboard", "klávesnice", "اختصار"],
        level: ConfigLevel::Full,
        owner: "settings.shortcuts",
        scope: ConfigScope::User,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.shortcuts"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "system.reset",
        category: "system",
        subcategory: "system.maintenance",
        title_key: "setup.step.reset",
        help_key: "setup.step.reset.help",
        goal_aliases: &["reset", "factory", "obnova", "إعادة تعيين"],
        level: ConfigLevel::Full,
        owner: "Settings reset",
        scope: ConfigScope::User,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &[],
        destination: ConfigDestination::OptionsTab("dialog.config.dangerous"),
        manual_only: true,
        agent_access: false,
        automated: false,
    },
    SettingDescriptor {
        id: "system.resources",
        category: "system",
        subcategory: "system.maintenance",
        title_key: "setup.step.resources",
        help_key: "setup.step.resources.help",
        goal_aliases: &["memory", "gpu", "resources", "paměť", "vram", "ذاكرة"],
        level: ConfigLevel::Advanced,
        owner: "rc_runtime::resource_coordination",
        scope: ConfigScope::Machine,
        kind: ConfigValueKind::ActionOnly,
        target: StepTarget::None,
        default_source: ValueSource::Default,
        prerequisites: &[],
        dependents: &["ai.localmaxxer", "ai.diagnostics"],
        destination: ConfigDestination::Native("resources"),
        manual_only: false,
        agent_access: true,
        automated: true,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueSource {
    Owner,
    Default,
    Inherited,
    Provider,
}

impl ValueSource {
    pub fn key(self) -> &'static str {
        match self {
            ValueSource::Owner => "setup.source.owner",
            ValueSource::Default => "setup.source.default",
            ValueSource::Inherited => "setup.source.inherited",
            ValueSource::Provider => "setup.source.provider",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Ok,
    NeedsInput,
    Warning,
    Unavailable,
    ManualOnly,
    Skipped,
}

impl StepStatus {
    pub fn key(self) -> &'static str {
        match self {
            StepStatus::Ok => "setup.status.ok",
            StepStatus::NeedsInput => "setup.status.needs_input",
            StepStatus::Warning => "setup.status.warning",
            StepStatus::Unavailable => "setup.status.unavailable",
            StepStatus::ManualOnly => "setup.status.manual_only",
            StepStatus::Skipped => "setup.status.skipped",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepState {
    pub step_id: String,
    pub title_key: String,
    pub current: ConfigValue,
    pub effective: ConfigValue,
    pub source: ValueSource,
    pub status: StepStatus,
    pub can_edit: bool,
    pub manual_only: bool,
    pub agent_access: bool,
    pub destination: String,
    pub prerequisites: Vec<String>,
    pub dependents: Vec<String>,
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    UnknownStep(String),
    UnknownTarget(String),
    TargetRequired,
    InvalidValue(String),
    ReadOnly(String),
    Stale,
    Conflict(String),
    Io(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::UnknownStep(id) => write!(f, "unknown configuration step '{id}'"),
            ConfigError::UnknownTarget(target) => write!(f, "unknown target '{target}'"),
            ConfigError::TargetRequired => {
                write!(f, "this step needs a target (connection or model id)")
            }
            ConfigError::InvalidValue(reason) => write!(f, "invalid value: {reason}"),
            ConfigError::ReadOnly(step) => {
                write!(f, "step '{step}' is manual-only or not directly writable")
            }
            ConfigError::Stale => {
                write!(f, "the settings changed since this proposal was prepared")
            }
            ConfigError::Conflict(reason) => write!(f, "conflict: {reason}"),
            ConfigError::Io(reason) => write!(f, "storage error: {reason}"),
        }
    }
}

impl std::error::Error for ConfigError {}

pub fn categories() -> &'static [ConfigCategory] {
    CATEGORIES
}

pub fn find_step(id: &str) -> Option<&'static SettingDescriptor> {
    STEPS.iter().find(|step| step.id == id)
}

pub fn steps_for_category(category: &str, level: ConfigLevel) -> Vec<&'static SettingDescriptor> {
    let mut steps: Vec<_> = STEPS
        .iter()
        .filter(|step| step.category == category && level.allows(step.level))
        .collect();
    steps.sort_by_key(|step| step.id);
    steps
}

/// Goal/intent search. Matches IDs, localization keys and goal aliases in English and Czech.
pub fn search(query: &str, level: ConfigLevel) -> Vec<&'static SettingDescriptor> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return STEPS
            .iter()
            .filter(|step| level.allows(step.level))
            .collect();
    }
    let tokens: Vec<&str> = query.split_whitespace().collect();
    let mut matches: Vec<(u8, &'static SettingDescriptor)> = STEPS
        .iter()
        .filter(|step| level.allows(step.level))
        .filter_map(|step| {
            let id = step.id.to_lowercase();
            let title = step.title_key.to_lowercase();
            let help = step.help_key.to_lowercase();
            let score = if id.contains(&query) || title.contains(&query) {
                3
            } else if step
                .goal_aliases
                .iter()
                .any(|alias| alias.to_lowercase().contains(&query))
            {
                2
            } else if tokens.iter().all(|token| {
                id.contains(token)
                    || title.contains(token)
                    || help.contains(token)
                    || step
                        .goal_aliases
                        .iter()
                        .any(|alias| alias.to_lowercase().contains(token))
            }) {
                1
            } else {
                return None;
            };
            Some((score, step))
        })
        .collect();
    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(b.1.id)));
    matches.into_iter().map(|(_, step)| step).collect()
}

fn sanitize_text(value: &str) -> Result<(), ConfigError> {
    if value.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
        return Err(ConfigError::InvalidValue(
            "value contains a control character".into(),
        ));
    }
    Ok(())
}

fn validate_font_family(family: &str) -> Result<(), ConfigError> {
    sanitize_text(family)?;
    if family.chars().count() > 200 {
        return Err(ConfigError::InvalidValue(
            "font family name is too long".into(),
        ));
    }
    Ok(())
}

fn font_value(fonts: &Fonts, role: &str) -> ConfigValue {
    match role {
        "text" => ConfigValue::font(fonts.ai.text_family.clone(), fonts.ai.text_size),
        "code" => ConfigValue::font(fonts.ai.code_family.clone(), fonts.ai.code_size),
        _ => ConfigValue::font(fonts.ai.activity_family.clone(), fonts.ai.activity_size),
    }
}

fn effective_font_value(settings: &Settings, role: &str) -> ConfigValue {
    let body = settings.display.font_size;
    let mono = settings.fonts.mono_size;
    let fonts = &settings.fonts;
    match role {
        "text" => ConfigValue::font(
            fonts
                .ai
                .effective_text_family(&fonts.body_family)
                .to_string(),
            Some(fonts.ai.effective_text_size(body)),
        ),
        "code" => ConfigValue::font(
            fonts
                .ai
                .effective_code_family(&fonts.mono_family)
                .to_string(),
            Some(fonts.ai.effective_code_size(mono)),
        ),
        _ => ConfigValue::font(
            fonts
                .ai
                .effective_activity_family(&fonts.mono_family)
                .to_string(),
            Some(fonts.ai.effective_activity_size(mono)),
        ),
    }
}

fn find_connection<'a>(
    settings: &'a Settings,
    id: &str,
) -> Result<&'a rc_core::providers::ProviderConnection, ConfigError> {
    settings
        .agent
        .model_catalog
        .connections
        .iter()
        .find(|connection| connection.id == id)
        .ok_or_else(|| ConfigError::UnknownTarget(id.to_string()))
}

fn find_model_index(settings: &Settings, target: &str) -> Result<usize, ConfigError> {
    settings
        .agent
        .model_catalog
        .models
        .iter()
        .position(|model| model.id == target || model.model_id == target)
        .ok_or_else(|| ConfigError::UnknownTarget(target.to_string()))
}

/// Current typed value of a step (raw owner value, not the inherited effective one).
pub fn read_value(
    settings: &Settings,
    step_id: &str,
    target: Option<&str>,
) -> Result<ConfigValue, ConfigError> {
    let step = find_step(step_id).ok_or_else(|| ConfigError::UnknownStep(step_id.into()))?;
    if step.target != StepTarget::None && target.is_none() {
        return Err(ConfigError::TargetRequired);
    }
    let value = match step_id {
        "language.ui" => ConfigValue::choice(settings.language.clone()),
        "appearance.theme" => ConfigValue::choice(settings.colors.theme.clone()),
        "appearance.fonts.ai.text" => font_value(&settings.fonts, "text"),
        "appearance.fonts.ai.code" => font_value(&settings.fonts, "code"),
        "appearance.fonts.ai.activity" => font_value(&settings.fonts, "activity"),
        "display.file-panel" => ConfigValue::number(settings.display.font_size as f64),
        "files.editor" => ConfigValue::number(settings.editor.font_size as f64),
        "files.packer" => ConfigValue::number(settings.packer.level as f64),
        "network.proxy" => ConfigValue::choice(match &settings.proxy {
            rc_core::network::ProxySettings::System => "system",
            rc_core::network::ProxySettings::Environment => "environment",
            rc_core::network::ProxySettings::Direct => "direct",
            rc_core::network::ProxySettings::Manual { .. } => "manual",
        }),
        "network.ftp" => ConfigValue::bool(settings.ftp.passive_mode),
        "security.policy" => ConfigValue::bool(settings.agent.require_confirmation),
        "agents.defaults" => ConfigValue::text(settings.agent.model.clone()),
        "ai.connection.enabled" => {
            let id = target.unwrap_or_default();
            let connection = find_connection(settings, id)?;
            ConfigValue::bool(connection.enabled)
        }
        "ai.connection.url" => {
            let id = target.unwrap_or_default().to_string();
            let connection = find_connection(settings, &id)?;
            ConfigValue::text(connection.base_url.clone())
        }
        "ai.connection.executable" => {
            let id = target.unwrap_or_default().to_string();
            let connection = find_connection(settings, &id)?;
            ConfigValue::text(
                connection
                    .executable_path()
                    .map(str::to_string)
                    .unwrap_or_default(),
            )
        }
        "ai.connection.models_dir" => {
            let id = target.unwrap_or_default().to_string();
            let connection = find_connection(settings, &id)?;
            ConfigValue::text(
                connection
                    .models_directory()
                    .map(str::to_string)
                    .unwrap_or_default(),
            )
        }
        "ai.model.manual_id" => {
            let index = find_model_index(settings, target.unwrap_or_default())?;
            ConfigValue::text(settings.agent.model_catalog.models[index].model_id.clone())
        }
        "ai.model.add" => {
            let id = target.unwrap_or_default().to_string();
            let connection = find_connection(settings, &id)?;
            ConfigValue::text(connection.manual_models.join(", "))
        }
        "ai.model.context" => {
            let index = find_model_index(settings, target.unwrap_or_default())?;
            let model = &settings.agent.model_catalog.models[index];
            ConfigValue::number(model.effective_context_tokens().unwrap_or(0) as f64)
        }
        "appearance.fonts.general" => ConfigValue::text(settings.fonts.body_family.clone()),
        "appearance.colors" | "wallet.page" | "ai.connections" | "ai.localmaxxer"
        | "ai.routing.default" | "ai.diagnostics" | "agents.prompts" | "agents.plugins"
        | "agents.mcp" | "system.shortcuts" | "system.reset" | "system.resources" => {
            summary_value(settings, step_id)
        }
        "network.github" | "wallet.credentials" => ConfigValue::SecretStatus {
            configured: !settings.agent.provider_url.is_empty()
                || settings
                    .agent
                    .research
                    .as_ref()
                    .and_then(|scope| scope.github.as_ref())
                    .and_then(|github| github.token_account.as_ref())
                    .is_some_and(|account| !account.trim().is_empty()),
            unlocked: false,
        },
        _ => return Err(ConfigError::UnknownStep(step_id.into())),
    };
    let _ = step;
    Ok(value)
}

fn summary_value(settings: &Settings, step_id: &str) -> ConfigValue {
    let catalog = &settings.agent.model_catalog;
    match step_id {
        "ai.connections" => ConfigValue::text(format!(
            "{} connection(s), {} model(s), {} enabled",
            catalog.connections.len(),
            catalog.models.len(),
            catalog.models.iter().filter(|model| model.enabled).count()
        )),
        "ai.localmaxxer" => {
            let connections: Vec<_> = catalog
                .connections
                .iter()
                .filter(|connection| connection.kind == ProviderKind::LocalMaxxer)
                .collect();
            if connections.is_empty() {
                ConfigValue::text("No LocalMaxxer connection configured")
            } else {
                ConfigValue::text(
                    connections
                        .iter()
                        .map(|connection| {
                            let exe = connection
                                .executable_path()
                                .map(|path| {
                                    if Path::new(path).is_file() {
                                        "executable found"
                                    } else {
                                        "executable missing"
                                    }
                                })
                                .unwrap_or("executable not chosen");
                            let models = catalog
                                .models
                                .iter()
                                .filter(|model| model.connection_id == connection.id)
                                .count();
                            let enabled = catalog
                                .models
                                .iter()
                                .filter(|model| {
                                    model.connection_id == connection.id && model.enabled
                                })
                                .count();
                            format!(
                                "{}: {exe}, {models} model(s), {enabled} enabled",
                                connection.id
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("; "),
                )
            }
        }
        "ai.routing.default" | "ai.routing" => {
            let routes: Vec<_> = catalog
                .routes
                .iter()
                .map(|route| format!("{}={}", route.task, route.model_ids.join(",")))
                .collect();
            ConfigValue::text(if routes.is_empty() {
                "No explicit task route".into()
            } else {
                routes.join("; ")
            })
        }
        "ai.diagnostics" => ConfigValue::text(format!(
            "{} configured model(s); deterministic diagnostics available",
            catalog.models.len()
        )),
        "appearance.colors" => ConfigValue::text(format!("theme: {}", settings.colors.theme)),
        "wallet.page" => ConfigValue::text(
            "Open the native wallet dialog to create, unlock or inspect credentials",
        ),
        "agents.prompts" => ConfigValue::text(format!(
            "{} prompt file(s); SOUL profiles are separate",
            settings.prompts.pinned.len()
        )),
        "agents.plugins" => ConfigValue::text(format!(
            "{} plugin(s) disabled",
            settings.plugins.disabled.len()
        )),
        "agents.mcp" => ConfigValue::text(format!(
            "{} MCP server(s) configured",
            settings.agent.clients.len()
        )),
        "system.shortcuts" => ConfigValue::text(format!(
            "{} custom shortcut override(s)",
            settings.shortcuts.len()
        )),
        "system.reset" => ConfigValue::text("Factory reset is manual-only and destructive"),
        "system.resources" => ConfigValue::text(
            "Measured hardware and reservations are shown by the diagnostics view",
        ),
        _ => ConfigValue::ActionOnly,
    }
}

fn effective_value(
    settings: &Settings,
    step_id: &str,
    target: Option<&str>,
) -> Result<ConfigValue, ConfigError> {
    match step_id {
        "appearance.fonts.ai.text" => Ok(effective_font_value(settings, "text")),
        "appearance.fonts.ai.code" => Ok(effective_font_value(settings, "code")),
        "appearance.fonts.ai.activity" => Ok(effective_font_value(settings, "activity")),
        _ => read_value(settings, step_id, target),
    }
}

fn write_value(
    settings: &mut Settings,
    step_id: &str,
    target: Option<&str>,
    value: &ConfigValue,
) -> Result<(), ConfigError> {
    let step = find_step(step_id).ok_or_else(|| ConfigError::UnknownStep(step_id.into()))?;
    if step.manual_only
        || matches!(
            step.kind,
            ConfigValueKind::ActionOnly | ConfigValueKind::SecretStatus
        )
    {
        return Err(ConfigError::ReadOnly(step_id.into()));
    }
    if step.target != StepTarget::None && target.is_none() {
        return Err(ConfigError::TargetRequired);
    }
    match step_id {
        "language.ui" => {
            let choice = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("language must be a choice".into()))?;
            validate_value(settings, step_id, target, value)?;
            settings.language = choice.to_string();
        }
        "appearance.theme" => {
            let choice = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("theme must be a choice".into()))?;
            validate_value(settings, step_id, target, value)?;
            settings.colors.theme = choice.to_string();
        }
        "appearance.fonts.ai.text"
        | "appearance.fonts.ai.code"
        | "appearance.fonts.ai.activity" => {
            let ConfigValue::FontStyle { family, size } = value else {
                return Err(ConfigError::InvalidValue(
                    "font step expects a font style".into(),
                ));
            };
            validate_value(settings, step_id, target, value)?;
            let role = match step_id {
                "appearance.fonts.ai.text" => 0,
                "appearance.fonts.ai.code" => 1,
                _ => 2,
            };
            let font = &mut settings.fonts.ai;
            match role {
                0 => {
                    font.text_family = family.trim().to_string();
                    font.text_size = *size;
                }
                1 => {
                    font.code_family = family.trim().to_string();
                    font.code_size = *size;
                }
                _ => {
                    font.activity_family = family.trim().to_string();
                    font.activity_size = *size;
                }
            }
        }
        "appearance.fonts.general" => {
            let family = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("font family must be text".into()))?;
            validate_font_family(family)?;
            settings.fonts.body_family = family.trim().to_string();
        }
        "display.file-panel" => {
            let number = value
                .as_number()
                .ok_or_else(|| ConfigError::InvalidValue("font size must be a number".into()))?;
            validate_value(settings, step_id, target, value)?;
            settings.display.font_size = number as f32;
        }
        "files.editor" => {
            let number = value.as_number().ok_or_else(|| {
                ConfigError::InvalidValue("editor font size must be a number".into())
            })?;
            validate_value(settings, step_id, target, value)?;
            settings.editor.font_size = number as f32;
        }
        "files.packer" => {
            let number = value
                .as_number()
                .ok_or_else(|| ConfigError::InvalidValue("packer level must be a number".into()))?;
            validate_value(settings, step_id, target, value)?;
            settings.packer.level = number as u8;
        }
        "network.proxy" => {
            let choice = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("proxy must be a choice".into()))?;
            validate_value(settings, step_id, target, value)?;
            settings.proxy = match choice {
                "system" => rc_core::network::ProxySettings::System,
                "environment" => rc_core::network::ProxySettings::Environment,
                "direct" => rc_core::network::ProxySettings::Direct,
                _ => {
                    return Err(ConfigError::InvalidValue(
                        "manual proxy needs the Proxy settings page".into(),
                    ));
                }
            };
        }
        "network.ftp" => {
            let value = value.as_bool().ok_or_else(|| {
                ConfigError::InvalidValue("ftp passive mode must be a boolean".into())
            })?;
            settings.ftp.passive_mode = value;
        }
        "security.policy" => {
            let value = value.as_bool().ok_or_else(|| {
                ConfigError::InvalidValue("confirmation must be a boolean".into())
            })?;
            settings.agent.require_confirmation = value;
        }
        "agents.defaults" => {
            let value = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("agent model must be text".into()))?;
            sanitize_text(value)?;
            settings.agent.model = value.trim().to_string();
        }
        "ai.connection.enabled" => {
            let id = target.unwrap_or_default();
            let current = find_connection(settings, id)?.enabled;
            let new = value
                .as_bool()
                .ok_or_else(|| ConfigError::InvalidValue("enabled must be a boolean".into()))?;
            let _ = current;
            settings
                .agent
                .model_catalog
                .connections
                .iter_mut()
                .find(|connection| connection.id == id)
                .expect("checked above")
                .enabled = new;
        }
        "ai.connection.url" => {
            let id = target.unwrap_or_default().to_string();
            let value = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("endpoint must be text".into()))?
                .trim()
                .to_string();
            if value.is_empty() || !(value.starts_with("http://") || value.starts_with("https://"))
            {
                return Err(ConfigError::InvalidValue(
                    "endpoint must start with http:// or https://".into(),
                ));
            }
            settings
                .agent
                .model_catalog
                .connections
                .iter_mut()
                .find(|connection| connection.id == id)
                .ok_or(ConfigError::UnknownTarget(id))?
                .base_url = value;
        }
        "ai.connection.executable" => {
            let id = target.unwrap_or_default().to_string();
            let value = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("executable path must be text".into()))?
                .trim()
                .to_string();
            if value.is_empty() {
                return Err(ConfigError::InvalidValue(
                    "executable path must not be empty".into(),
                ));
            }
            let connection = settings
                .agent
                .model_catalog
                .connections
                .iter_mut()
                .find(|connection| connection.id == id)
                .ok_or_else(|| ConfigError::UnknownTarget(id.clone()))?;
            connection.executable = Some(value);
        }
        "ai.connection.models_dir" => {
            let id = target.unwrap_or_default().to_string();
            let value = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("models directory must be text".into()))?
                .trim()
                .to_string();
            let connection = settings
                .agent
                .model_catalog
                .connections
                .iter_mut()
                .find(|connection| connection.id == id)
                .ok_or_else(|| ConfigError::UnknownTarget(id.clone()))?;
            if value.is_empty() {
                connection.models_dir = None;
            } else {
                connection.models_dir = Some(value);
            }
        }
        "ai.model.manual_id" => {
            let value = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("model identifier must be text".into()))?
                .trim()
                .to_string();
            if value.is_empty() {
                return Err(ConfigError::InvalidValue(
                    "model identifier must not be empty".into(),
                ));
            }
            let index = find_model_index(settings, target.unwrap_or_default())?;
            let connection_id = settings.agent.model_catalog.models[index]
                .connection_id
                .clone();
            settings.agent.model_catalog.models[index].model_id = value.clone();
            if let Some(connection) = settings
                .agent
                .model_catalog
                .connections
                .iter_mut()
                .find(|connection| connection.id == connection_id)
                && !connection.manual_models.iter().any(|id| id == &value)
            {
                connection.manual_models.push(value);
            }
        }
        "ai.model.add" => {
            let id = target.unwrap_or_default().to_string();
            let model_id = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("model identifier must be text".into()))?
                .trim()
                .to_string();
            if model_id.is_empty() || model_id.len() > 200 {
                return Err(ConfigError::InvalidValue(
                    "model identifier must be 1-200 characters".into(),
                ));
            }
            if !settings
                .agent
                .model_catalog
                .connections
                .iter()
                .any(|connection| connection.id == id)
            {
                return Err(ConfigError::UnknownTarget(id));
            }
            if let Some(connection) = settings
                .agent
                .model_catalog
                .connections
                .iter_mut()
                .find(|connection| connection.id == id)
                && !connection
                    .manual_models
                    .iter()
                    .any(|entry| entry == &model_id)
            {
                connection.manual_models.push(model_id.clone());
            }
            if !settings
                .agent
                .model_catalog
                .models
                .iter()
                .any(|model| model.connection_id == id && model.model_id == model_id)
            {
                let mut profile_id = format!("{id}:{model_id}");
                let mut suffix = 2;
                while settings
                    .agent
                    .model_catalog
                    .models
                    .iter()
                    .any(|model| model.id == profile_id)
                {
                    profile_id = format!("{id}:{model_id}#{suffix}");
                    suffix += 1;
                }
                settings
                    .agent
                    .model_catalog
                    .models
                    .push(rc_core::model_catalog::ModelProfile {
                        id: profile_id,
                        connection_id: id,
                        model_id,
                        enabled: true,
                        capabilities: std::collections::BTreeSet::from([
                            rc_core::model_catalog::Capability::Text,
                        ]),
                        ..rc_core::model_catalog::ModelProfile::default()
                    });
            }
        }
        "ai.model.context" => {
            let index = find_model_index(settings, target.unwrap_or_default())?;
            let context = value
                .as_number()
                .ok_or_else(|| ConfigError::InvalidValue("context must be a number".into()))?;
            validate_value(settings, step_id, target, value)?;
            settings.agent.model_catalog.models[index].context_tokens = Some(context as u64);
        }
        _ => return Err(ConfigError::ReadOnly(step_id.into())),
    }
    Ok(())
}

/// Offline validation of a proposed value. Never writes and never probes the network.
pub fn validate_value(
    _settings: &Settings,
    step_id: &str,
    _target: Option<&str>,
    value: &ConfigValue,
) -> Result<(), ConfigError> {
    let step = find_step(step_id).ok_or_else(|| ConfigError::UnknownStep(step_id.into()))?;
    if step.manual_only {
        return Err(ConfigError::ReadOnly(step_id.into()));
    }
    match step.kind {
        ConfigValueKind::Choice(choices) => {
            let text = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("expected a choice".into()))?;
            sanitize_text(text)?;
            if !choices.contains(&text) {
                return Err(ConfigError::InvalidValue(format!(
                    "'{text}' is not one of {}",
                    choices.join(", ")
                )));
            }
        }
        ConfigValueKind::Number { min, max } => {
            let number = value
                .as_number()
                .ok_or_else(|| ConfigError::InvalidValue("expected a number".into()))?;
            if !number.is_finite() || number < min || number > max {
                return Err(ConfigError::InvalidValue(format!(
                    "{number} is outside {min}..{max}"
                )));
            }
        }
        ConfigValueKind::FontStyle => {
            let ConfigValue::FontStyle { family, size } = value else {
                return Err(ConfigError::InvalidValue("expected a font style".into()));
            };
            validate_font_family(family)?;
            if let Some(size) = size
                && (!size.is_finite() || !(8.0..=48.0).contains(size))
            {
                return Err(ConfigError::InvalidValue(
                    "font size must be 8..48 pt".into(),
                ));
            }
        }
        ConfigValueKind::Text => {
            let text = value
                .as_str()
                .ok_or_else(|| ConfigError::InvalidValue("expected text".into()))?;
            sanitize_text(text)?;
        }
        ConfigValueKind::Bool => {
            value
                .as_bool()
                .ok_or_else(|| ConfigError::InvalidValue("expected a boolean".into()))?;
        }
        ConfigValueKind::ActionOnly | ConfigValueKind::SecretStatus => {
            return Err(ConfigError::ReadOnly(step_id.into()));
        }
    }
    Ok(())
}

/// Host facts an inspection may consult.
///
/// This is deliberately plain data: an inspection that receives this record cannot start a
/// process, download anything or open a socket. The host probe is a passive file-existence
/// check only, and tests supply their own record so the result is deterministic on machines
/// with and without an installed engine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InspectionEnvironment {
    /// The LocalMaxxer engine executable proposed for this host, when one was found on disk.
    pub localmaxxer_executable: Option<PathBuf>,
}

impl InspectionEnvironment {
    /// Read the real host facts. Only checks whether the proposed engine path exists as a file;
    /// it never executes, spawns or contacts the engine.
    pub fn probe_host() -> Self {
        Self {
            localmaxxer_executable: default_localmaxxer_executable(),
        }
    }

    /// True when the proposed LocalMaxxer engine file is present, checked passively on disk.
    pub fn localmaxxer_installed(&self) -> bool {
        self.localmaxxer_executable
            .as_ref()
            .is_some_and(|path| path.is_file())
    }
}

/// Inspect current state, effective value and deterministic prerequisites/evidence.
pub fn inspect(
    settings: &Settings,
    step_id: &str,
    target: Option<&str>,
    skipped: &[String],
) -> Result<StepState, ConfigError> {
    inspect_with_environment(
        settings,
        step_id,
        target,
        skipped,
        &InspectionEnvironment::probe_host(),
    )
}

/// Inspect one step against an explicit environment record (fixtures, tests and callers that
/// already hold a passive probe result).
pub fn inspect_with_environment(
    settings: &Settings,
    step_id: &str,
    target: Option<&str>,
    skipped: &[String],
    environment: &InspectionEnvironment,
) -> Result<StepState, ConfigError> {
    let step = find_step(step_id).ok_or_else(|| ConfigError::UnknownStep(step_id.into()))?;
    let current = read_value(settings, step_id, target)?;
    let effective = effective_value(settings, step_id, target)?;
    let mut evidence = Vec::new();
    let mut status = if step.manual_only {
        StepStatus::ManualOnly
    } else {
        StepStatus::Ok
    };
    let source = if step.manual_only
        || matches!(
            step.kind,
            ConfigValueKind::ActionOnly | ConfigValueKind::SecretStatus
        ) {
        ValueSource::Default
    } else if match &current {
        ConfigValue::FontStyle { family, size } => !family.trim().is_empty() || size.is_some(),
        _ => false,
    } {
        ValueSource::Owner
    } else {
        step.default_source
    };
    match step_id {
        "language.ui" => {
            if !LANGUAGES.contains(&settings.language.as_str()) {
                status = StepStatus::Warning;
                evidence.push("language.unsupported".into());
            } else {
                evidence.push(format!(
                    "language={} direction={}",
                    settings.language, settings.text_direction
                ));
            }
        }
        "appearance.theme" => {
            if !LIGHT_DARK.contains(&settings.colors.theme.as_str()) {
                status = StepStatus::Warning;
                evidence.push("theme.custom-or-unknown".into());
            }
        }
        "appearance.fonts.ai.text"
        | "appearance.fonts.ai.code"
        | "appearance.fonts.ai.activity" => {
            evidence.push(format!(
                "file panel font size={} stays independent",
                settings.display.font_size
            ));
        }
        "network.proxy" => {
            if matches!(
                settings.proxy,
                rc_core::network::ProxySettings::Manual { .. }
            ) {
                evidence.push("manual proxy: host/port are configured on the Proxy page".into());
            }
        }
        "ai.connections" => {
            let catalog = &settings.agent.model_catalog;
            let enabled_connections = catalog.connections.iter().filter(|c| c.enabled).count();
            let enabled_models = catalog.models.iter().filter(|m| m.enabled).count();
            evidence.push(format!("{enabled_connections} enabled connection(s)"));
            evidence.push(format!("{enabled_models} enabled model(s)"));
            if catalog.connections.is_empty() || enabled_connections == 0 {
                status = StepStatus::NeedsInput;
                evidence.push("ai.no_connection".into());
            } else if enabled_models == 0 {
                status = StepStatus::NeedsInput;
                evidence.push("ai.no_enabled_model".into());
            }
        }
        "ai.connection.enabled" => {
            let id = target.unwrap_or_default();
            let connection = find_connection(settings, id)?;
            let models: Vec<_> = settings
                .agent
                .model_catalog
                .models
                .iter()
                .filter(|model| model.connection_id == id)
                .collect();
            evidence.push(format!(
                "{} model(s), {} enabled; endpoint {}",
                models.len(),
                models.iter().filter(|model| model.enabled).count(),
                if connection.is_native_process() {
                    "native process"
                } else {
                    "HTTP"
                }
            ));
        }
        "ai.localmaxxer" => {
            let connections: Vec<_> = settings
                .agent
                .model_catalog
                .connections
                .iter()
                .filter(|connection| connection.kind == ProviderKind::LocalMaxxer)
                .collect();
            if connections.is_empty() {
                status = StepStatus::NeedsInput;
                evidence.push("ai.localmaxxer.not_configured".into());
                evidence.push(format!(
                    "detected executable: {}",
                    if environment.localmaxxer_installed() {
                        "found (passive check, not started)"
                    } else {
                        "not found"
                    }
                ));
            } else {
                for connection in &connections {
                    let Some(executable) = connection.executable_path() else {
                        status = StepStatus::NeedsInput;
                        evidence.push(format!("{}: executable not chosen", connection.id));
                        continue;
                    };
                    if !Path::new(executable).is_file() {
                        status = StepStatus::Warning;
                        evidence.push(format!("{}: executable missing on disk", connection.id));
                    } else {
                        evidence.push(format!("{}: executable file present", connection.id));
                    }
                    if let Some(dir) = connection.models_directory() {
                        if !Path::new(dir).is_dir() {
                            status = StepStatus::Warning;
                            evidence.push(format!("{}: models directory missing", connection.id));
                        } else {
                            evidence.push(format!("{}: models directory present", connection.id));
                        }
                    }
                    let models: Vec<_> = settings
                        .agent
                        .model_catalog
                        .models
                        .iter()
                        .filter(|model| model.connection_id == connection.id)
                        .collect();
                    if models.is_empty() {
                        status = StepStatus::NeedsInput;
                        evidence.push(format!("{}: no model discovered yet", connection.id));
                    } else {
                        evidence.push(format!(
                            "{}: {} model(s), {} enabled",
                            connection.id,
                            models.len(),
                            models.iter().filter(|model| model.enabled).count()
                        ));
                        if models.iter().all(|model| !model.enabled) {
                            status = StepStatus::NeedsInput;
                            evidence.push("ai.localmaxxer.no_enabled_model".into());
                        }
                    }
                }
            }
        }
        "ai.model.context" => {
            let index = find_model_index(settings, target.unwrap_or_default())?;
            let model = &settings.agent.model_catalog.models[index];
            if model.context_tokens.is_none() {
                evidence.push("inherited from provider-reported capacity".into());
            } else {
                evidence.push("owner-selected context ceiling".into());
            }
            if let Some(max_output) = model.max_output_tokens
                && model
                    .effective_context_tokens()
                    .is_some_and(|context| max_output > context)
            {
                status = StepStatus::Warning;
                evidence.push("ai.model.output-exceeds-context".into());
            }
        }
        "wallet.credentials" | "network.github" => {
            if let ConfigValue::SecretStatus {
                configured,
                unlocked,
            } = &current
            {
                evidence.push(if *configured {
                    "credential slot has a stored reference".into()
                } else {
                    "no credential stored".into()
                });
                evidence.push(if *unlocked {
                    "wallet unlocked".into()
                } else {
                    "wallet locked or status only available in the native dialog".into()
                });
            }
        }
        "ai.routing.default" => {
            if settings.agent.model_catalog.routes.is_empty() {
                status = StepStatus::NeedsInput;
                evidence.push(
                    "no explicit route; chat may still use the selected/default model".into(),
                );
            }
        }
        "ai.diagnostics" | "agents.defaults" | "agents.prompts" | "agents.plugins"
        | "agents.mcp" | "system.shortcuts" | "system.reset" | "system.resources"
        | "wallet.page" | "appearance.colors" => {}
        _ => {}
    }
    if skipped.iter().any(|id| id == step_id) {
        status = StepStatus::Skipped;
    }
    Ok(StepState {
        step_id: step.id.to_string(),
        title_key: step.title_key.to_string(),
        current,
        effective,
        source,
        status,
        can_edit: !step.manual_only
            && !matches!(
                step.kind,
                ConfigValueKind::ActionOnly | ConfigValueKind::SecretStatus
            ),
        manual_only: step.manual_only,
        agent_access: step.agent_access,
        destination: step.destination.code().to_string(),
        prerequisites: step.prerequisites.iter().map(|id| id.to_string()).collect(),
        dependents: step.dependents.iter().map(|id| id.to_string()).collect(),
        evidence,
    })
}

/// An intent-level patch for a single step. Derived changes are computed by `propose`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigPatch {
    pub step_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub value: ConfigValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeReason {
    Direct,
    ConnectionDisabled,
    ConnectionEnabled,
    ModelDisabled,
    RouteUpdated,
    ChatDefaultCleared,
    OutputLimited,
    FontInheritance,
}

impl ChangeReason {
    pub fn key(self) -> &'static str {
        match self {
            ChangeReason::Direct => "setup.reason.direct",
            ChangeReason::ConnectionDisabled => "setup.reason.connection_disabled",
            ChangeReason::ConnectionEnabled => "setup.reason.connection_enabled",
            ChangeReason::ModelDisabled => "setup.reason.model_disabled",
            ChangeReason::RouteUpdated => "setup.reason.route_updated",
            ChangeReason::ChatDefaultCleared => "setup.reason.chat_default_cleared",
            ChangeReason::OutputLimited => "setup.reason.output_limited",
            ChangeReason::FontInheritance => "setup.reason.font_inheritance",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlannedChange {
    pub step_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub before: ConfigValue,
    pub after: ConfigValue,
    pub derived: bool,
    pub reason: String,
    pub visible_at_level: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProposalWarning {
    pub code: String,
    pub detail: String,
}

/// A reviewed plan. Preparing it writes nothing; applying requires the same baseline revision.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigProposal {
    pub id: String,
    pub step_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub baseline_revision: u64,
    pub patch: ConfigPatch,
    pub changes: Vec<PlannedChange>,
    pub warnings: Vec<ProposalWarning>,
    pub verification: Vec<String>,
    pub reversible: bool,
    pub requires_owner_approval: bool,
}

/// Restart-safe reference to the existing configuration-history material. The snapshot itself is
/// never serialized inside an ordinary receipt; it stays in the bounded history store.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReceiptReference {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_file_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_file_digest: Option<String>,
    #[serde(default)]
    pub before_revision: u64,
    #[serde(default)]
    pub after_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplyReceipt {
    pub proposal_id: String,
    pub step_id: String,
    pub before_revision: u64,
    pub after_revision: u64,
    pub changes: Vec<PlannedChange>,
    pub reverted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable: Option<ApplyReceiptReference>,
    #[serde(skip)]
    before: Option<Settings>,
}

impl ApplyReceipt {
    /// Attach the restart-safe history reference to a freshly applied receipt.
    pub fn with_durable_reference(mut self, reference: ApplyReceiptReference) -> Self {
        self.durable = Some(reference);
        self
    }

    /// Rebuild an owner-facing receipt from durable evidence after restart. The settings
    /// snapshot is deliberately absent; revert uses the referenced history version instead.
    pub fn from_persisted(
        proposal_id: impl Into<String>,
        step_id: impl Into<String>,
        before_revision: u64,
        after_revision: u64,
        reverted: bool,
        reference: ApplyReceiptReference,
    ) -> Self {
        Self {
            proposal_id: proposal_id.into(),
            step_id: step_id.into(),
            before_revision,
            after_revision,
            changes: Vec::new(),
            reverted,
            durable: Some(reference),
            before: None,
        }
    }

    pub fn has_snapshot(&self) -> bool {
        self.before.is_some()
    }
}

/// Stable FNV-1a revision of the serialized settings. Used to detect stale proposals and edits.
pub fn revision(settings: &Settings) -> u64 {
    let encoded = serde_json::to_string(settings).unwrap_or_default();
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in encoded.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn plan_change(
    step_id: &str,
    target: Option<&str>,
    before: ConfigValue,
    after: ConfigValue,
    derived: bool,
    reason: ChangeReason,
) -> PlannedChange {
    PlannedChange {
        step_id: step_id.to_string(),
        target: target.map(str::to_string),
        before,
        after,
        derived,
        reason: reason.key().to_string(),
        visible_at_level: if derived {
            ConfigLevel::Simple.label_key().to_string()
        } else {
            "direct".into()
        },
    }
}

fn apply_patch(
    settings: &mut Settings,
    patch: &ConfigPatch,
) -> Result<Vec<PlannedChange>, ConfigError> {
    let step =
        find_step(&patch.step_id).ok_or_else(|| ConfigError::UnknownStep(patch.step_id.clone()))?;
    if step.target != StepTarget::None && patch.target.is_none() {
        return Err(ConfigError::TargetRequired);
    }
    validate_value(
        settings,
        &patch.step_id,
        patch.target.as_deref(),
        &patch.value,
    )?;
    let before = read_value(settings, &patch.step_id, patch.target.as_deref())?;
    let mut changes = vec![plan_change(
        &patch.step_id,
        patch.target.as_deref(),
        before,
        patch.value.clone(),
        false,
        ChangeReason::Direct,
    )];
    write_value(
        settings,
        &patch.step_id,
        patch.target.as_deref(),
        &patch.value,
    )?;
    match patch.step_id.as_str() {
        "ai.connection.enabled" => {
            let id = patch.target.clone().unwrap_or_default();
            let enabled = patch.value.as_bool().unwrap_or(true);
            if !enabled {
                let model_ids: Vec<String> = settings
                    .agent
                    .model_catalog
                    .models
                    .iter()
                    .filter(|model| model.connection_id == id && model.enabled)
                    .map(|model| model.id.clone())
                    .collect();
                for model_id in &model_ids {
                    if let Some(model) = settings
                        .agent
                        .model_catalog
                        .models
                        .iter_mut()
                        .find(|model| model.id == *model_id)
                    {
                        model.enabled = false;
                        changes.push(plan_change(
                            "ai.model.enabled",
                            Some(model_id),
                            ConfigValue::bool(true),
                            ConfigValue::bool(false),
                            true,
                            ChangeReason::ModelDisabled,
                        ));
                    }
                }
                for route in &mut settings.agent.model_catalog.routes {
                    let original = route.model_ids.clone();
                    route.model_ids.retain(|model| !model_ids.contains(model));
                    if original != route.model_ids {
                        changes.push(plan_change(
                            "ai.routing.models",
                            Some(&route.task),
                            ConfigValue::text(original.join(",")),
                            ConfigValue::text(route.model_ids.join(",")),
                            true,
                            ChangeReason::RouteUpdated,
                        ));
                    }
                }
                if let Some(preference) = settings.agent.chat_model.clone() {
                    let referenced = match &preference {
                        rc_core::ai_configuration::ChatPreference::Automatic => None,
                        rc_core::ai_configuration::ChatPreference::Manual { id, .. } => {
                            model_ids.iter().find(|model_id| *model_id == id).cloned()
                        }
                    };
                    if let Some(referenced) = referenced {
                        settings.agent.chat_model =
                            Some(rc_core::ai_configuration::ChatPreference::Automatic);
                        changes.push(plan_change(
                            "ai.chat.default",
                            None,
                            ConfigValue::text(referenced),
                            ConfigValue::text("automatic"),
                            true,
                            ChangeReason::ChatDefaultCleared,
                        ));
                    }
                }
            }
        }
        "ai.model.context" => {
            let index = find_model_index(settings, patch.target.as_deref().unwrap_or_default())?;
            let context = patch.value.as_number().unwrap_or(0.0) as u64;
            let model = &mut settings.agent.model_catalog.models[index];
            if let Some(max_output) = model.max_output_tokens
                && max_output > context.saturating_mul(3) / 4
            {
                let limited = (context * 3 / 4).max(1);
                let before = ConfigValue::number(max_output as f64);
                model.max_output_tokens = Some(limited);
                changes.push(plan_change(
                    "ai.model.max_output",
                    Some(&model.id),
                    before,
                    ConfigValue::number(limited as f64),
                    true,
                    ChangeReason::OutputLimited,
                ));
            }
        }
        _ => {}
    }
    Ok(changes)
}

/// Refuse a candidate configuration only when it would introduce a validation finding that
/// the baseline did not already have.
///
/// This keeps independent recovery safe: an unrelated pre-existing broken connection stays
/// visible and diagnosable, while a repair of another connection can proceed as long as it
/// removes or leaves existing findings untouched. Global invariants (duplicate ids, dangling
/// references, quota/route dependencies, invalid limits) are still enforced: introducing or
/// changing any finding fails the proposal/apply with that finding named.
fn ensure_no_new_catalog_findings(
    baseline: &Settings,
    candidate: &Settings,
) -> Result<(), ConfigError> {
    let mut remaining = baseline.agent.model_catalog.validate_findings();
    for finding in candidate.agent.model_catalog.validate_findings() {
        if let Some(index) = remaining.iter().position(|known| known == &finding) {
            remaining.remove(index);
        } else {
            return Err(ConfigError::InvalidValue(format!(
                "the resulting model catalogue is not valid: {} ({})",
                finding.detail, finding.subject
            )));
        }
    }
    Ok(())
}

/// Prepare a reviewed change without writing. Detects direct and derived changes.
pub fn propose(
    settings: &Settings,
    patch: ConfigPatch,
    baseline_revision: u64,
) -> Result<ConfigProposal, ConfigError> {
    if revision(settings) != baseline_revision {
        return Err(ConfigError::Stale);
    }
    let mut draft = settings.clone();
    let changes = apply_patch(&mut draft, &patch)?;
    let mut warnings = Vec::new();
    let mut verification = Vec::new();
    match patch.step_id.as_str() {
        "language.ui" => {
            verification.push("setup.verify.language".into());
        }
        "appearance.fonts.ai.text"
        | "appearance.fonts.ai.code"
        | "appearance.fonts.ai.activity" => {
            verification.push("setup.verify.ai_fonts".into());
            warnings.push(ProposalWarning {
                code: "setup.warning.file_fonts_unchanged".into(),
                detail: "file manager typography stays unchanged".into(),
            });
        }
        "network.proxy" => {
            warnings.push(ProposalWarning {
                code: "setup.warning.proxy_retest".into(),
                detail: "connections and downloads that use the proxy need a fresh test".into(),
            });
            verification.push("setup.verify.proxy".into());
        }
        "ai.connection.enabled" => {
            warnings.push(ProposalWarning {
                code: "setup.warning.provider_dependents".into(),
                detail: "models, routes and defaults on this connection are revalidated".into(),
            });
            verification.push("setup.verify.provider".into());
        }
        "ai.connection.url"
        | "ai.connection.executable"
        | "ai.connection.models_dir"
        | "ai.model.manual_id"
        | "ai.model.add" => {
            warnings.push(ProposalWarning {
                code: "setup.warning.provider_retest".into(),
                detail: "the connection and its models must be rechecked after this change".into(),
            });
            verification.push("setup.verify.provider".into());
        }
        "appearance.theme" => {
            if patch.value.as_str() == Some("high-contrast") {
                verification.push("setup.verify.contrast".into());
            }
        }
        "ai.model.context" => {
            verification.push("setup.verify.model_context".into());
        }
        _ => {}
    }
    ensure_no_new_catalog_findings(settings, &draft)?;
    Ok(ConfigProposal {
        id: format!("cfg-{baseline_revision:x}-{:x}", revision(&draft)),
        step_id: patch.step_id.clone(),
        target: patch.target.clone(),
        baseline_revision,
        patch,
        changes,
        warnings,
        verification,
        reversible: true,
        requires_owner_approval: false,
    })
}

/// Apply a reviewed proposal at its matching baseline. Returns a receipt for reversible changes.
pub fn apply(
    settings: &mut Settings,
    proposal: &ConfigProposal,
) -> Result<ApplyReceipt, ConfigError> {
    if revision(settings) != proposal.baseline_revision {
        return Err(ConfigError::Stale);
    }
    let before = settings.clone();
    let before_revision = proposal.baseline_revision;
    let mut draft = settings.clone();
    let changes = apply_patch(&mut draft, &proposal.patch)?;
    if changes != proposal.changes {
        return Err(ConfigError::Stale);
    }
    ensure_no_new_catalog_findings(settings, &draft)?;
    *settings = draft;
    Ok(ApplyReceipt {
        proposal_id: proposal.id.clone(),
        step_id: proposal.step_id.clone(),
        before_revision,
        after_revision: revision(settings),
        changes,
        reverted: false,
        durable: None,
        before: Some(before),
    })
}

/// Revert supported changes only if nothing else edited the settings since the receipt.
pub fn revert(settings: &mut Settings, receipt: &mut ApplyReceipt) -> Result<(), ConfigError> {
    if receipt.reverted {
        return Err(ConfigError::Conflict(
            "this change was already reverted".into(),
        ));
    }
    if revision(settings) != receipt.after_revision {
        return Err(ConfigError::Stale);
    }
    let Some(before) = receipt.before.take() else {
        return Err(ConfigError::Conflict(
            "no reversible snapshot for this change".into(),
        ));
    };
    *settings = before;
    receipt.reverted = true;
    Ok(())
}

/// Deterministic, offline diagnosis for one step. No network or process probe is performed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepDiagnosis {
    pub step_id: String,
    pub status: StepStatus,
    pub findings: Vec<String>,
    pub suggested_step: Option<String>,
    pub suggested_value: Option<ConfigValue>,
}

pub fn diagnose(settings: &Settings, step_id: &str, target: Option<&str>) -> StepDiagnosis {
    diagnose_with_environment(
        settings,
        step_id,
        target,
        &InspectionEnvironment::probe_host(),
    )
}

/// Diagnose one step against an explicit environment record.
pub fn diagnose_with_environment(
    settings: &Settings,
    step_id: &str,
    target: Option<&str>,
    environment: &InspectionEnvironment,
) -> StepDiagnosis {
    let state = inspect_with_environment(settings, step_id, target, &[], environment).unwrap_or(
        StepState {
            step_id: step_id.to_string(),
            title_key: String::new(),
            current: ConfigValue::ActionOnly,
            effective: ConfigValue::ActionOnly,
            source: ValueSource::Default,
            status: StepStatus::Unavailable,
            can_edit: false,
            manual_only: true,
            agent_access: false,
            destination: String::new(),
            prerequisites: Vec::new(),
            dependents: Vec::new(),
            evidence: vec!["unknown-step".into()],
        },
    );
    let mut suggested_step = None;
    let mut suggested_value = None;
    if state.status == StepStatus::NeedsInput {
        match step_id {
            "language.ui" => {
                suggested_step = Some("language.ui".into());
                suggested_value = Some(ConfigValue::choice("en"));
            }
            "appearance.theme" => {
                suggested_step = Some("appearance.theme".into());
                suggested_value = Some(ConfigValue::choice("light"));
            }
            "ai.localmaxxer" => {
                if settings
                    .agent
                    .model_catalog
                    .connections
                    .iter()
                    .all(|connection| connection.kind != ProviderKind::LocalMaxxer)
                {
                    suggested_step = Some("ai.localmaxxer".into());
                } else if let Some(profile) = settings
                    .agent
                    .model_catalog
                    .models
                    .iter()
                    .find(|model| !model.enabled)
                {
                    suggested_step = Some("ai.model.enabled".into());
                    suggested_value = Some(ConfigValue::bool(true));
                    let _ = profile;
                }
            }
            "ai.connections" => {
                suggested_step = Some("ai.connections".into());
            }
            _ => {}
        }
    }
    StepDiagnosis {
        step_id: state.step_id,
        status: state.status,
        findings: state.evidence,
        suggested_step,
        suggested_value,
    }
}

// ---------------------------------------------------------------------------
// Durable, non-secret setup progress and reviewed changes
// ---------------------------------------------------------------------------

/// Non-secret progress of the Guide. Written atomically with a schema version; never contains
/// settings values, credentials, paths or private content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetupProgress {
    pub schema_version: u16,
    pub step_id: String,
    pub level: ConfigLevel,
    pub assistance: AssistanceMode,
    pub visited: Vec<String>,
    pub completed: Vec<String>,
    pub skipped: Vec<String>,
    pub welcome_dismissed: bool,
}

pub const PROGRESS_SCHEMA_VERSION: u16 = 1;

impl Default for SetupProgress {
    fn default() -> Self {
        Self {
            schema_version: PROGRESS_SCHEMA_VERSION,
            step_id: "language.ui".into(),
            level: ConfigLevel::Simple,
            assistance: AssistanceMode::Manual,
            visited: Vec::new(),
            completed: Vec::new(),
            skipped: Vec::new(),
            welcome_dismissed: false,
        }
    }
}

/// Load saved setup progress. A corrupt or future-version file is reported, never reset silently.
pub fn load_progress(path: &Path) -> Result<Option<SetupProgress>, ConfigError> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|error| ConfigError::Io(error.to_string()))?;
    let progress: SetupProgress = serde_json::from_str(&text)
        .map_err(|error| ConfigError::Io(format!("setup progress is unreadable: {error}")))?;
    if progress.schema_version > PROGRESS_SCHEMA_VERSION || progress.schema_version == 0 {
        return Err(ConfigError::Io(format!(
            "setup progress schema {} is not supported",
            progress.schema_version
        )));
    }
    if find_step(&progress.step_id).is_none() {
        return Err(ConfigError::Io(
            "setup progress names an unknown step".into(),
        ));
    }
    Ok(Some(progress))
}

/// Persist non-secret progress atomically through the shared validated writer.
pub fn save_progress(path: &Path, progress: &SetupProgress) -> Result<(), ConfigError> {
    if progress.schema_version != PROGRESS_SCHEMA_VERSION {
        return Err(ConfigError::InvalidValue(
            "progress schema version mismatch".into(),
        ));
    }
    if find_step(&progress.step_id).is_none() {
        return Err(ConfigError::UnknownStep(progress.step_id.clone()));
    }
    let text = serde_json::to_string_pretty(progress)
        .map_err(|error| ConfigError::InvalidValue(error.to_string()))?;
    rc_core::atomic_file::write_validated_atomic(path, text.as_bytes(), |bytes| {
        let candidate: SetupProgress = serde_json::from_slice(bytes)
            .map_err(|error| format!("setup progress cannot be read back: {error}"))?;
        if candidate.schema_version != PROGRESS_SCHEMA_VERSION {
            return Err("schema version changed during write".into());
        }
        Ok(())
    })
    .map_err(|error| ConfigError::Io(error.to_string()))
}

/// Remove saved progress only after an explicit completed setup (caller decides).
pub fn clear_progress(path: &Path) -> Result<(), ConfigError> {
    if path.exists() {
        std::fs::remove_file(path).map_err(|error| ConfigError::Io(error.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::ai_configuration::ChatPreference;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
    use rc_core::providers::{ProviderConnection, ProviderKind};

    fn ai_settings() -> Settings {
        let mut settings = Settings::default();
        settings.fonts.body_family = "Custom File Face".into();
        settings.display.font_size = 15.0;
        settings.fonts.mono_size = 13.0;
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![ProviderConnection {
                id: "lmx".into(),
                kind: ProviderKind::LocalMaxxer,
                executable: Some("C:/tools/lmx-engine.exe".into()),
                ..ProviderConnection::default()
            }],
            models: vec![ModelProfile {
                id: "lmx-qwen".into(),
                connection_id: "lmx".into(),
                model_id: "qwen4-35b-a3b".into(),
                enabled: true,
                local: true,
                context_tokens: Some(32_768),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["lmx-qwen".into()],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        };
        settings.agent.chat_model = Some(ChatPreference::Manual {
            id: "lmx-qwen".into(),
            binding: rc_core::generation::GenerationBinding::routed(
                &rc_core::providers::resolve(&settings.agent.model_catalog, "lmx-qwen").unwrap(),
            ),
            fallback: false,
        });
        settings
    }

    #[test]
    fn registry_has_unique_stable_ids_and_search_by_intent_and_czech() {
        let ids: std::collections::BTreeSet<_> = STEPS.iter().map(|step| step.id).collect();
        assert_eq!(ids.len(), STEPS.len(), "step ids are unique");
        let category_ids: std::collections::BTreeSet<_> =
            CATEGORIES.iter().map(|category| category.id).collect();
        assert_eq!(category_ids.len(), CATEGORIES.len());
        for step in STEPS {
            assert!(
                category_ids.contains(step.category),
                "{} has a category",
                step.id
            );
            for prerequisite in step.prerequisites {
                assert!(
                    find_step(prerequisite).is_some(),
                    "{} prerequisite {prerequisite}",
                    step.id
                );
            }
            for dependent in step.dependents {
                assert!(
                    find_step(dependent).is_some()
                        || matches!(
                            *dependent,
                            "ai.model.enabled" | "ai.routing.models" | "ai.chat.default"
                        ),
                    "{} dependent {dependent}",
                    step.id
                );
            }
        }
        let found = search(
            "make chat easier to read make replies larger",
            ConfigLevel::Simple,
        );
        assert!(
            found
                .iter()
                .any(|step| step.id == "appearance.fonts.ai.text"),
            "{:?}",
            found.iter().map(|step| step.id).collect::<Vec<_>>()
        );
        assert!(
            search("větší písmo chatu", ConfigLevel::Simple)
                .iter()
                .any(|step| step.id == "appearance.fonts.ai.text")
        );
        assert!(
            search("localmaxxer", ConfigLevel::Simple)
                .iter()
                .any(|step| step.id == "ai.localmaxxer")
        );
        assert!(
            !search("shortcut", ConfigLevel::Simple)
                .iter()
                .any(|step| step.id == "system.shortcuts")
        );
        assert!(
            search("shortcut", ConfigLevel::Full)
                .iter()
                .any(|step| step.id == "system.shortcuts")
        );
        assert!(
            categories()
                .iter()
                .any(|category| category.id == "language")
        );
        assert_eq!(STEPS[0].id, "language.ui");
    }

    #[test]
    fn ai_font_changes_only_ai_role_inherit_keeps_file_manager_and_reverts() {
        let mut settings = ai_settings();
        let state = inspect(&settings, "appearance.fonts.ai.text", None, &[]).unwrap();
        assert_eq!(
            state.effective,
            ConfigValue::font("Custom File Face", Some(15.0))
        );
        let baseline = revision(&settings);
        let patch = ConfigPatch {
            step_id: "appearance.fonts.ai.text".into(),
            target: None,
            value: ConfigValue::font("", Some(22.0)),
        };
        let proposal = propose(&settings, patch, baseline).unwrap();
        assert_eq!(settings.fonts.ai.text_size, None, "propose writes nothing");
        assert_eq!(proposal.changes.len(), 1);
        assert!(
            proposal
                .warnings
                .iter()
                .any(|warning| warning.code == "setup.warning.file_fonts_unchanged")
        );
        let mut receipt = apply(&mut settings, &proposal).unwrap();
        assert_eq!(settings.fonts.ai.text_size, Some(22.0));
        assert_eq!(
            settings.display.font_size, 15.0,
            "file panel size untouched"
        );
        assert_eq!(settings.fonts.body_family, "Custom File Face");
        assert_eq!(
            inspect(&settings, "appearance.fonts.ai.text", None, &[])
                .unwrap()
                .effective,
            ConfigValue::font("Custom File Face", Some(22.0))
        );
        // Reset to inheritance keeps the file face.
        let baseline = revision(&settings);
        let proposal = propose(
            &settings,
            ConfigPatch {
                step_id: "appearance.fonts.ai.text".into(),
                target: None,
                value: ConfigValue::font("", None),
            },
            baseline,
        )
        .unwrap();
        let mut reset = apply(&mut settings, &proposal).unwrap();
        assert_eq!(settings.fonts.ai.text_size, None);
        assert_eq!(settings.fonts.body_family, "Custom File Face");
        revert(&mut settings, &mut reset).unwrap();
        assert_eq!(settings.fonts.ai.text_size, Some(22.0));
        revert(&mut settings, &mut receipt).unwrap();
        assert_eq!(settings.fonts.ai.text_size, None);
        assert!(
            revert(&mut settings, &mut receipt).is_err(),
            "double revert refused"
        );
    }

    #[test]
    fn stale_proposals_and_concurrent_edits_are_rejected_and_manual_only_is_read_only() {
        let mut settings = ai_settings();
        let baseline = revision(&settings);
        let proposal = propose(
            &settings,
            ConfigPatch {
                step_id: "appearance.theme".into(),
                target: None,
                value: ConfigValue::choice("dark"),
            },
            baseline,
        )
        .unwrap();
        // Manual edit while the proposal is pending.
        settings.language = "cs".into();
        assert_eq!(apply(&mut settings, &proposal), Err(ConfigError::Stale));
        let baseline = revision(&settings);
        let proposal = propose(
            &settings,
            ConfigPatch {
                step_id: "appearance.theme".into(),
                target: None,
                value: ConfigValue::choice("dark"),
            },
            baseline,
        )
        .unwrap();
        let mut receipt = apply(&mut settings, &proposal).unwrap();
        // Another edit after apply blocks a blind revert.
        settings.fonts.mono_size = 16.0;
        assert_eq!(revert(&mut settings, &mut receipt), Err(ConfigError::Stale));
        assert_eq!(settings.fonts.mono_size, 16.0);
        // Manual-only / secret steps never accept values or expose secrets.
        let wallet = inspect(&settings, "wallet.credentials", None, &[]).unwrap();
        assert!(wallet.manual_only);
        assert!(matches!(wallet.current, ConfigValue::SecretStatus { .. }));
        assert_eq!(
            validate_value(
                &settings,
                "wallet.credentials",
                None,
                &ConfigValue::text("secret")
            ),
            Err(ConfigError::ReadOnly("wallet.credentials".into()))
        );
        assert_eq!(
            propose(
                &settings,
                ConfigPatch {
                    step_id: "system.reset".into(),
                    target: None,
                    value: ConfigValue::bool(true),
                },
                revision(&settings),
            ),
            Err(ConfigError::ReadOnly("system.reset".into()))
        );
    }

    #[test]
    fn disabling_a_provider_derives_model_route_and_default_changes_without_losing_them() {
        let mut settings = ai_settings();
        let before = settings.clone();
        let proposal = propose(
            &settings,
            ConfigPatch {
                step_id: "ai.connection.enabled".into(),
                target: Some("lmx".into()),
                value: ConfigValue::bool(false),
            },
            revision(&settings),
        )
        .unwrap();
        assert!(proposal.changes.len() >= 4, "{:?}", proposal.changes);
        assert_eq!(proposal.changes[1].step_id, "ai.model.enabled");
        assert_eq!(proposal.changes[1].target.as_deref(), Some("lmx-qwen"));
        assert!(
            proposal
                .changes
                .iter()
                .any(|change| change.step_id == "ai.routing.models")
        );
        assert!(
            proposal
                .changes
                .iter()
                .any(|change| change.step_id == "ai.chat.default")
        );
        assert!(
            proposal
                .warnings
                .iter()
                .any(|warning| warning.code == "setup.warning.provider_dependents")
        );
        // Proposal still changed nothing.
        assert_eq!(settings, before);
        let mut receipt = apply(&mut settings, &proposal).unwrap();
        assert!(!settings.agent.model_catalog.connections[0].enabled);
        assert!(!settings.agent.model_catalog.models[0].enabled);
        assert!(settings.agent.model_catalog.routes[0].model_ids.is_empty());
        assert!(matches!(
            settings.agent.chat_model,
            Some(ChatPreference::Automatic)
        ));
        // Individual profile overrides survive; the disabled model kept its identity and context.
        assert_eq!(
            settings.agent.model_catalog.models[0].context_tokens,
            Some(32_768)
        );
        revert(&mut settings, &mut receipt).unwrap();
        assert_eq!(settings, before);
    }

    #[test]
    fn lowering_context_caps_an_oversized_output_limit_and_validates_ranges() {
        let mut settings = ai_settings();
        settings.agent.model_catalog.models[0].max_output_tokens = Some(4_000);
        let proposal = propose(
            &settings,
            ConfigPatch {
                step_id: "ai.model.context".into(),
                target: Some("lmx-qwen".into()),
                value: ConfigValue::number(1_024.0),
            },
            revision(&settings),
        )
        .unwrap();
        assert!(
            proposal
                .changes
                .iter()
                .any(|change| change.step_id == "ai.model.max_output")
        );
        let mut receipt = apply(&mut settings, &proposal).unwrap();
        assert_eq!(
            settings.agent.model_catalog.models[0].context_tokens,
            Some(1_024)
        );
        assert_eq!(
            settings.agent.model_catalog.models[0].max_output_tokens,
            Some(768)
        );
        assert_eq!(
            validate_value(
                &settings,
                "ai.model.context",
                Some("lmx-qwen"),
                &ConfigValue::number(10.0)
            ),
            Err(ConfigError::InvalidValue(
                "10 is outside 512..2097152".into()
            ))
        );
        revert(&mut settings, &mut receipt).unwrap();
        assert_eq!(
            settings.agent.model_catalog.models[0].max_output_tokens,
            Some(4_000)
        );
    }

    #[test]
    fn localmaxxer_inspection_is_passive_and_reports_missing_or_ready_parts() {
        let mut settings = ai_settings();
        settings.agent.model_catalog.connections.clear();
        // Missing executable: deterministic on a clean machine with explicit environment.
        let missing = InspectionEnvironment::default();
        let empty =
            inspect_with_environment(&settings, "ai.localmaxxer", None, &[], &missing).unwrap();
        assert_eq!(empty.status, StepStatus::NeedsInput);
        assert!(
            empty
                .evidence
                .iter()
                .any(|line| line.contains("detected executable: not found"))
        );
        // Installed executable: the fixture file is only inspected on disk, never executed.
        let dir = tempfile::tempdir().unwrap();
        let fake_engine = dir.path().join(if cfg!(windows) {
            "lmx-engine.exe"
        } else {
            "lmx-engine"
        });
        let marker = dir.path().join("engine-was-started.marker");
        let probe_script = format!(
            "{}\n{}\n",
            if cfg!(windows) {
                "@echo off"
            } else {
                "#!/bin/sh"
            },
            if cfg!(windows) {
                format!("echo started > \"{}\"", marker.display())
            } else {
                format!("touch '{}'", marker.display())
            }
        );
        std::fs::write(&fake_engine, &probe_script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_engine, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let installed = InspectionEnvironment {
            localmaxxer_executable: Some(fake_engine.clone()),
        };
        let found =
            inspect_with_environment(&settings, "ai.localmaxxer", None, &[], &installed).unwrap();
        assert_eq!(found.status, StepStatus::NeedsInput);
        assert!(
            found
                .evidence
                .iter()
                .any(|line| line.contains("found (passive check, not started)"))
        );
        assert!(
            !marker.exists(),
            "passive inspection must never execute the engine"
        );
        assert_eq!(
            std::fs::read_to_string(&fake_engine).unwrap(),
            probe_script,
            "inspection must not modify the executable"
        );
        // A proposed path that is not a file is still reported as missing.
        let dangling = InspectionEnvironment {
            localmaxxer_executable: Some(dir.path().join("absent-engine")),
        };
        let absent =
            inspect_with_environment(&settings, "ai.localmaxxer", None, &[], &dangling).unwrap();
        assert!(
            absent
                .evidence
                .iter()
                .any(|line| line.contains("detected executable: not found"))
        );
        let state =
            inspect_with_environment(&settings, "ai.localmaxxer", None, &[], &missing).unwrap();
        assert_eq!(state.evidence.len(), 2);
        assert!(
            state
                .evidence
                .iter()
                .any(|line| line.contains("not_configured"))
        );
        settings
            .agent
            .model_catalog
            .connections
            .push(ProviderConnection {
                id: "lmx".into(),
                kind: ProviderKind::LocalMaxxer,
                executable: Some("C:/tools/lmx-engine.exe".into()),
                ..ProviderConnection::default()
            });
        let with_bad_path =
            inspect_with_environment(&settings, "ai.localmaxxer", None, &[], &missing).unwrap();
        assert_eq!(with_bad_path.status, StepStatus::Warning);
        assert!(
            with_bad_path
                .evidence
                .iter()
                .any(|line| line.contains("executable missing on disk"))
        );
        let diagnostic = diagnose_with_environment(&settings, "ai.localmaxxer", None, &missing);
        assert_eq!(diagnostic.status, StepStatus::Warning);
        // An explicit fixture executable present on disk is reported as present.
        let mut with_good_path = settings.clone();
        with_good_path.agent.model_catalog.connections[0].executable =
            Some(fake_engine.to_string_lossy().into_owned());
        let ready =
            inspect_with_environment(&with_good_path, "ai.localmaxxer", None, &[], &installed)
                .unwrap();
        assert!(
            ready
                .evidence
                .iter()
                .any(|line| line.contains("executable file present"))
        );
        assert!(!marker.exists(), "inspection still never starts the engine");
    }

    #[test]
    fn progress_round_trips_atomically_and_corruption_is_reported_not_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setup-guide.json");
        assert_eq!(load_progress(&path).unwrap(), None);
        let progress = SetupProgress {
            step_id: "appearance.fonts.ai.text".into(),
            level: ConfigLevel::Full,
            assistance: AssistanceMode::Delegate,
            visited: vec!["language.ui".into(), "appearance.fonts.ai.text".into()],
            skipped: vec!["ai.connections".into()],
            ..SetupProgress::default()
        };
        save_progress(&path, &progress).unwrap();
        let loaded = load_progress(&path).unwrap().unwrap();
        assert_eq!(loaded, progress);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("Custom File Face"));
        assert!(!text.contains("lmx-engine"));
        assert!(!text.contains("token"));
        // Corrupt file is reported, never silently replaced by defaults.
        std::fs::write(&path, "{ not json").unwrap();
        assert!(load_progress(&path).is_err());
        assert!(std::fs::read_to_string(&path).unwrap().contains("not json"));
        // Future schema is refused.
        std::fs::write(
            &path,
            r#"{"schema_version":99,"step_id":"language.ui","level":"simple","assistance":"manual","visited":[],"completed":[],"skipped":[],"welcome_dismissed":false}"#,
        )
        .unwrap();
        assert!(load_progress(&path).is_err());
        clear_progress(&path).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn skipped_steps_are_reported_without_marking_dependents_working() {
        let settings = ai_settings();
        let state = inspect(
            &settings,
            "appearance.theme",
            None,
            &["appearance.theme".into()],
        )
        .unwrap();
        assert_eq!(state.status, StepStatus::Skipped);
        let ai = inspect(
            &settings,
            "ai.localmaxxer",
            None,
            &["ai.localmaxxer".into()],
        )
        .unwrap();
        assert_eq!(ai.status, StepStatus::Skipped);
        let language = inspect(&settings, "language.ui", None, &[]).unwrap();
        assert_eq!(language.status, StepStatus::Ok);
    }

    #[test]
    fn independent_connection_repair_succeeds_while_unrelated_invalid_connection_stays_visible() {
        let mut settings = ai_settings();
        settings
            .agent
            .model_catalog
            .connections
            .push(ProviderConnection {
                id: "broken".into(),
                kind: ProviderKind::Ollama,
                base_url: String::new(),
                ..ProviderConnection::default()
            });
        let baseline_findings = settings.agent.model_catalog.validate_findings();
        assert!(baseline_findings.iter().any(|finding| {
            finding.code == "connection.invalid" && finding.subject == "broken"
        }));
        assert!(
            settings.agent.model_catalog.validate().is_err(),
            "the unrelated invalid connection exists before the repair"
        );
        let baseline_revision = revision(&settings);
        let before_lmx = settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == "lmx")
            .unwrap()
            .clone();
        let before_broken = settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == "broken")
            .unwrap()
            .clone();
        let proposal = propose(
            &settings,
            ConfigPatch {
                step_id: "ai.connection.executable".into(),
                target: Some("lmx".into()),
                value: ConfigValue::text("C:/tools/lmx-engine-v2.exe"),
            },
            baseline_revision,
        )
        .expect("an unrelated pre-existing invalid connection must not block this repair");
        // Proposing writes nothing: the baseline and its findings are unchanged.
        assert_eq!(revision(&settings), baseline_revision);
        assert_eq!(
            settings.agent.model_catalog.validate_findings(),
            baseline_findings
        );
        assert!(
            proposal
                .warnings
                .iter()
                .all(|warning| !warning.detail.contains("no base URL")),
            "baseline findings are not rewritten into the candidate"
        );
        let mut updated = settings.clone();
        let receipt = apply(&mut updated, &proposal).unwrap();
        let lmx = updated
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == "lmx")
            .unwrap();
        assert_eq!(
            lmx.executable.as_deref(),
            Some("C:/tools/lmx-engine-v2.exe")
        );
        // The unrelated broken connection is not deleted, disabled or rewritten.
        let broken = updated
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == "broken")
            .unwrap();
        assert_eq!(broken, &before_broken);
        assert_eq!(broken.base_url, "");
        assert!(broken.enabled);
        // Other fields of the target connection and all unrelated settings are unchanged.
        let mut expected_lmx = before_lmx.clone();
        expected_lmx.executable = Some("C:/tools/lmx-engine-v2.exe".into());
        assert_eq!(lmx, &expected_lmx);
        assert_eq!(updated.language, settings.language);
        assert_eq!(updated.display, settings.display);
        assert_eq!(updated.fonts, settings.fonts);
        assert_eq!(
            updated.agent.model_catalog.validate_findings(),
            baseline_findings,
            "the pre-existing invalid state remains visible and unchanged"
        );
        assert!(updated.agent.model_catalog.validate().is_err());
        // The existing revert contract restores exactly the previous configuration.
        let mut receipt = receipt;
        revert(&mut updated, &mut receipt).unwrap();
        assert_eq!(revision(&updated), baseline_revision);
        assert_eq!(
            updated.agent.model_catalog.validate_findings(),
            baseline_findings
        );
    }

    #[test]
    fn a_change_that_introduces_a_new_catalogue_finding_is_refused_even_with_baseline_broken() {
        let mut settings = ai_settings();
        settings
            .agent
            .model_catalog
            .connections
            .push(ProviderConnection {
                id: "broken".into(),
                kind: ProviderKind::Ollama,
                base_url: String::new(),
                ..ProviderConnection::default()
            });
        settings
            .agent
            .model_catalog
            .connections
            .push(ProviderConnection {
                id: "cloud".into(),
                kind: ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                ..ProviderConnection::default()
            });
        settings.agent.model_catalog.models.push(ModelProfile {
            id: "lmx-other".into(),
            connection_id: "lmx".into(),
            model_id: "other-model".into(),
            enabled: true,
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        });
        let baseline = revision(&settings);
        let baseline_findings = settings.agent.model_catalog.validate_findings();
        assert_eq!(baseline_findings.len(), 1);
        // Renaming an existing model to a model id already bound on the same connection creates
        // a new `model.duplicate_binding` finding; this is refused even though the unrelated
        // "broken" finding already exists.
        let err = propose(
            &settings,
            ConfigPatch {
                step_id: "ai.model.manual_id".into(),
                target: Some("lmx-other".into()),
                value: ConfigValue::text("qwen4-35b-a3b"),
            },
            baseline,
        )
        .expect_err("introducing a duplicate model binding must fail");
        let message = format!("{err:?}");
        assert!(matches!(err, ConfigError::InvalidValue(_)), "{message}");
        let message = err.to_string();
        assert!(message.contains("binds"), "{message}");
        assert!(message.contains("lmx-other"), "{message}");
        assert_eq!(revision(&settings), baseline);
        // A valid change to another connection still succeeds with the unrelated broken
        // connection present.
        let good = propose(
            &settings,
            ConfigPatch {
                step_id: "ai.connection.executable".into(),
                target: Some("lmx".into()),
                value: ConfigValue::text("C:/tools/lmx-engine-v3.exe"),
            },
            baseline,
        )
        .expect("valid repair still allowed");
        let mut updated = settings.clone();
        apply(&mut updated, &good).unwrap();
        let findings = updated.agent.model_catalog.validate_findings();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].subject, "broken");
        assert_eq!(findings[0].code, "connection.invalid");
        assert!(
            findings[0].detail.contains("no base URL"),
            "{}",
            findings[0].detail
        );
        assert!(
            !findings[0].detail.contains("http"),
            "finding details must not expose endpoint URLs: {}",
            findings[0].detail
        );
    }

    #[test]
    fn apply_rechecks_new_catalog_findings_before_writing_anything() {
        let mut settings = ai_settings();
        settings
            .agent
            .model_catalog
            .connections
            .push(ProviderConnection {
                id: "broken".into(),
                kind: ProviderKind::Ollama,
                base_url: String::new(),
                ..ProviderConnection::default()
            });
        settings
            .agent
            .model_catalog
            .connections
            .push(ProviderConnection {
                id: "cloud".into(),
                kind: ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                ..ProviderConnection::default()
            });
        settings.agent.model_catalog.models.push(ModelProfile {
            id: "lmx-other".into(),
            connection_id: "lmx".into(),
            model_id: "other-model".into(),
            enabled: true,
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        });
        let baseline = revision(&settings);
        let patch = ConfigPatch {
            step_id: "ai.model.manual_id".into(),
            target: Some("lmx-other".into()),
            value: ConfigValue::text("qwen4-35b-a3b"),
        };
        let mut draft = settings.clone();
        let changes = apply_patch(&mut draft, &patch).unwrap();
        let forged = ConfigProposal {
            id: "forged".into(),
            step_id: patch.step_id.clone(),
            target: patch.target.clone(),
            baseline_revision: baseline,
            patch,
            changes,
            warnings: Vec::new(),
            verification: Vec::new(),
            reversible: true,
            requires_owner_approval: true,
        };
        let err = apply(&mut settings, &forged).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidValue(_)), "{err:?}");
        assert_eq!(
            revision(&settings),
            baseline,
            "apply must not write on refusal"
        );
        assert_eq!(
            settings.agent.model_catalog.validate_findings().len(),
            1,
            "the baseline finding is unchanged"
        );
    }
}
