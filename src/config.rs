//! On-disk settings plus a DPAPI-protected store for gateway keys.
//!
//! Magpie is a local gateway: a connection needs an endpoint (`127.0.0.1:3425`
//! by default) and, only when the gateway is shared over the network, a gateway
//! key. Keys are encrypted with DPAPI (current Windows user) before they touch
//! the disk.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::warn;

/// Where a stock Magpie gateway listens.
pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:3425";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub endpoint: String,
    /// Poll cadence while no request is in flight.
    pub poll_seconds: u64,
    /// Faster cadence used while at least one request is still in flight.
    pub active_poll_seconds: u64,
    /// Cadence for the usage history page. The gateway rebuilds the window's
    /// totals on every read, so this stays slower than the live feed.
    pub history_seconds: u64,
    pub row_limit: i64,
    /// Usage window sent to `/v1/magpie/usage/requests`: `today`, `7d`, `30d`,
    /// `all`, a rolling `last:1h`/`last:24h`, or `YYYY-MM-DD..YYYY-MM-DD`.
    /// The panel only shows the newest rows, so the default is a short rolling
    /// window; it costs the gateway far less than a long history.
    pub period: String,
    /// Environment variable read for a gateway key instead of the stored blob.
    /// Empty disables it.
    pub gateway_key_env_var: String,
    pub always_on_top: bool,
    pub pin_position: bool,
    pub always_on_bottom: bool,
    /// Whether `window.width`/`height` are logical (96-DPI) units. Configs
    /// written before this existed stored device pixels, so an older file has
    /// this false and its size is converted once, on load.
    pub logical_window: bool,
    /// Body font size in pixels at the 96-DPI baseline. The whole panel scales
    /// in proportion with it, so this is the single knob for text size.
    pub font_size: f32,
    /// Installed font family for Latin, digits and punctuation. Empty uses the
    /// built-in fallback chain.
    pub font_family: String,
    /// Installed font family for Chinese. Empty follows `font_family` when that
    /// face has Chinese glyphs, otherwise the built-in fallback chain.
    pub cjk_font_family: String,
    /// Panel opacity in percent (10–100).
    pub opacity: u8,
    /// Colors for model and provider names only; surfaces and status colors stay fixed.
    pub name_color_theme: NameColorTheme,
    /// Saved Magpie gateways. All of them are polled and their requests merged
    /// into one list; keys live in the encrypted blob under the same ids.
    pub accounts: Vec<Account>,
    /// (connection, provider) pairs whose requests are hidden from the list.
    pub hidden_providers: Vec<HiddenProvider>,
    /// Providers whose account id may show in the table. Empty hides every
    /// account; a listed provider still needs multiple accounts to qualify.
    pub account_providers: Vec<String>,
    /// Model-name abbreviations applied before display.
    pub model_aliases: Vec<NameAlias>,
    /// Supplier-name abbreviations applied before display.
    pub provider_aliases: Vec<NameAlias>,
    /// Caller-name (agent) abbreviations applied before display.
    pub agent_aliases: Vec<NameAlias>,
    /// Table columns the user switched off. Empty means everything is shown.
    pub hidden_fields: Vec<DisplayField>,
    /// Column order, including hidden columns. Missing fields are appended in default order.
    #[serde(deserialize_with = "deserialize_field_order")]
    pub field_order: Vec<DisplayField>,
    /// Put live requests before finished ones, keeping newest first in each group.
    pub live_first: bool,
    /// Group displayed finished rows by model, effort, provider and session,
    /// then by status within each group, leaving live slots unchanged.
    #[serde(alias = "groupByModel")]
    pub auto_group: bool,
    /// Paint a Fable row's model name red when its uncached input (`in`) is
    /// above the alert threshold.
    pub fable_input_alert: bool,
    /// Paint the status dot yellow when the upstream reply declares a model
    /// other than the one Magpie selected for the request.
    pub model_mismatch_alert: bool,
    /// Show a failed request's error type in the cache column instead of its
    /// HTTP status code. Off by default; an empty type falls back to the code.
    pub cache_error_type: bool,
    pub window: WindowState,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NameColorTheme {
    Nord,
    OneDark,
    Dracula,
    // Serde requires the fallback variant to be last; ALL defines the UI order.
    #[default]
    #[serde(other)]
    Classic,
}

impl NameColorTheme {
    pub const ALL: [Self; 4] = [Self::Classic, Self::Nord, Self::OneDark, Self::Dracula];

    pub fn label(self) -> &'static str {
        match self {
            Self::Classic => "经典",
            Self::Nord => "Nord",
            Self::OneDark => "One Dark",
            Self::Dracula => "Dracula",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowLevel {
    Normal,
    Topmost,
    Bottommost,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowState {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Rows the panel shows by default.
pub const DEFAULT_ROWS: usize = 12;

/// Body font size bounds in px at the 96-DPI baseline.
pub const FONT_SIZE_MIN: f32 = 6.0;
pub const FONT_SIZE_MAX: f32 = 50.0;
/// Panel opacity bounds in percent at the 96-DPI baseline.
pub const OPACITY_MIN: u8 = 10;
pub const OPACITY_MAX: u8 = 100;

impl Default for WindowState {
    fn default() -> Self {
        WindowState {
            // Negative coordinates mean "not positioned yet"; the window is
            // parked at the top-right of the work area on first launch.
            x: -1,
            y: -1,
            width: 720,
            height: crate::ui::layout::height_for_rows(DEFAULT_ROWS, 1.0),
        }
    }
}

/// Columns hidden out of the box: a Magpie row carries far more than fits a
/// panel-wide table, so the everyday readings start visible and the rest are
/// one settings click away.
pub const DEFAULT_HIDDEN_FIELDS: &[DisplayField] = &[
    DisplayField::UpstreamModel,
    DisplayField::Protocol,
    DisplayField::CacheWrite,
    DisplayField::Cost,
    DisplayField::Completion,
    DisplayField::Source,
    DisplayField::Account,
];

impl Default for Config {
    fn default() -> Self {
        Config {
            endpoint: DEFAULT_ENDPOINT.into(),
            poll_seconds: 5,
            active_poll_seconds: 1,
            history_seconds: 15,
            row_limit: DEFAULT_ROWS as i64,
            period: "last:1h".into(),
            gateway_key_env_var: "MAGPIE_GATEWAY_KEY".into(),
            font_size: 12.5,
            font_family: String::new(),
            cjk_font_family: String::new(),
            opacity: 100,
            name_color_theme: NameColorTheme::Classic,
            always_on_top: true,
            pin_position: false,
            always_on_bottom: false,
            logical_window: true,
            accounts: Vec::new(),
            hidden_providers: Vec::new(),
            account_providers: Vec::new(),
            model_aliases: Vec::new(),
            provider_aliases: Vec::new(),
            agent_aliases: Vec::new(),
            hidden_fields: DEFAULT_HIDDEN_FIELDS.to_vec(),
            field_order: DisplayField::ALL.to_vec(),
            live_first: false,
            auto_group: false,
            fable_input_alert: true,
            model_mismatch_alert: true,
            cache_error_type: false,
            window: WindowState::default(),
        }
    }
}

/// One saved Magpie gateway. Non-secret: the gateway key lives in the encrypted
/// blob under the same `id`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    /// Label the user typed when adding the connection.
    pub name: String,
    pub endpoint: String,
}

/// One provider of one connection whose requests the panel does not show.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HiddenProvider {
    pub account_id: String,
    pub provider: String,
}

/// One display-name abbreviation, e.g. `deepseek` -> `ds`: every occurrence of
/// `from` in the displayed name (compared case-insensitively) is replaced with
/// `to`. An empty `to` deletes the matches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NameAlias {
    pub from: String,
    pub to: String,
    /// Icon file (PNG/JPEG) a matching row wears. Any kind may use it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub logo: String,
    /// Fill behind the icon, `#RRGGBB` (or `#AARRGGBB`), or `white`/`白色`.
    /// Empty, `none`, `transparent` or `透明` leaves the icon on its own.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub logo_bg: String,
}

/// Case-insensitive substring test, matching how aliases replace names.
fn contains_ci(haystack: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    !needle.is_empty()
        && haystack
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Colour behind a model icon. Empty, `none`, `transparent` or `透明` means no
/// fill; `white` or `白色` means opaque white.
pub fn parse_logo_bg(text: &str) -> Option<u32> {
    let text = text.trim();
    if text.is_empty()
        || text.eq_ignore_ascii_case("none")
        || text.eq_ignore_ascii_case("transparent")
        || text == "透明"
    {
        return None;
    }
    if text.eq_ignore_ascii_case("white") || text == "白色" {
        return Some(0xFFFF_FFFF);
    }
    parse_hex_color(text)
}

/// `#RGB`, `#RRGGBB` or `#AARRGGBB` as ARGB. The leading `#` is optional.
fn parse_hex_color(text: &str) -> Option<u32> {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 => {
            let mut rgb = [0u32; 3];
            for (slot, byte) in rgb.iter_mut().zip(hex.bytes()) {
                *slot = (byte as char).to_digit(16)? * 0x11;
            }
            Some(0xFF00_0000 | (rgb[0] << 16) | (rgb[1] << 8) | rgb[2])
        }
        6 => Some(0xFF00_0000 | u32::from_str_radix(hex, 16).ok()?),
        8 => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}

/// The icon a model mapping attaches to the rows it matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLogo {
    /// Path to an image file.
    pub source: String,
    /// ARGB fill behind the icon; `None` draws the image alone.
    pub bg: Option<u32>,
}

/// Which display name an alias list rewrites.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AliasKind {
    /// 模型: requested and selected model names. The served name stays raw.
    #[default]
    Model,
    /// 供应商: the provider that answered.
    Provider,
    /// 发起方: the application that sent the call.
    Agent,
}

impl AliasKind {
    /// Every kind, in the order the settings window offers them.
    pub const ALL: [AliasKind; 3] = [AliasKind::Model, AliasKind::Provider, AliasKind::Agent];

    pub fn label(self) -> &'static str {
        match self {
            AliasKind::Model => "模型",
            AliasKind::Provider => "供应商",
            AliasKind::Agent => "发起方",
        }
    }
}

/// One informational table column. ALL defines the default display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DisplayField {
    /// 流式: whether the reply was streamed. Shown as one character right
    /// after the status dot.
    Stream,
    /// 模型: the model that actually served the request.
    Model,
    /// 声明模型: the model string the provider's reply carried.
    UpstreamModel,
    /// 协议: inbound endpoint, and the upstream one when converted.
    Protocol,
    /// 应用: the agent that sent the call.
    Agent,
    /// 供应商: the provider that answered.
    Provider,
    /// Legacy: the key name used to be its own column. It now rides in the
    /// provider cell as `provider(key)`, so this variant is accepted when an
    /// older config lists it but never becomes a column.
    ProviderKey,
    Tokens,
    /// 缓存: prompt cache read rate.
    Cache,
    /// 写缓存: tokens written into the prompt cache.
    CacheWrite,
    /// 速度: tokens per second.
    Speed,
    /// 重试: attempts beyond the first.
    Retry,
    /// 费用: estimated cost in USD.
    Cost,
    /// 首字: time to first token.
    FirstToken,
    /// 总时间: total latency. Always shown right after `FirstToken` when both
    /// are on; the pair shares one position in the column order.
    TotalTime,
    /// Legacy: the two latency readings used to share one column. Accepted
    /// when an older config lists it; loading splits it into `FirstToken` and
    /// `TotalTime` in place.
    Latency,
    /// 补全: completion tokens, with the reasoning share called out.
    Completion,
    /// 来源: the client endpoint and the host it was sent to.
    Source,
    /// 错误: only the HTTP status code; messages belong in the detail popup.
    /// The cache column already shows this code on failed rows, so the column
    /// only appears when the cache column is switched off.
    Error,
    /// 连接: which saved gateway the request came from.
    Account,
    /// 创建时间: relative timestamp.
    CreatedAt,
}

impl DisplayField {
    /// Every configurable column, in default order. The legacy `Latency`
    /// column is absent: it only exists to read older configs.
    pub const ALL: [DisplayField; 19] = [
        DisplayField::Stream,
        DisplayField::Model,
        DisplayField::UpstreamModel,
        DisplayField::Protocol,
        DisplayField::Agent,
        DisplayField::Provider,
        DisplayField::Tokens,
        DisplayField::Cache,
        DisplayField::CacheWrite,
        DisplayField::Speed,
        DisplayField::Retry,
        DisplayField::Cost,
        DisplayField::FirstToken,
        DisplayField::TotalTime,
        DisplayField::Completion,
        DisplayField::Source,
        DisplayField::Error,
        DisplayField::Account,
        DisplayField::CreatedAt,
    ];

    /// The two latency columns. They share one position and always appear in
    /// this order: first token, then total time.
    pub const LATENCY_PAIR: [DisplayField; 2] = [DisplayField::FirstToken, DisplayField::TotalTime];

    /// Whether the column is one half of the split latency pair.
    pub fn is_latency_half(self) -> bool {
        matches!(self, DisplayField::FirstToken | DisplayField::TotalTime)
    }

    /// Name shown on the settings checkbox.
    pub fn label(self) -> &'static str {
        match self {
            DisplayField::Stream => "流式",
            DisplayField::Model => "模型(思考强度)",
            DisplayField::UpstreamModel => "上游回复的模型",
            DisplayField::Protocol => "接口类型",
            DisplayField::Agent => "agent",
            DisplayField::Provider => "供应商",
            DisplayField::ProviderKey => "上游密钥 · 已并入供应商",
            DisplayField::Tokens => "词元",
            DisplayField::Cache => "缓存命中率",
            DisplayField::CacheWrite => "写缓存 · 写入词元",
            DisplayField::Speed => "速度 · tps",
            DisplayField::Retry => "重试次数",
            DisplayField::Cost => "估算费用",
            DisplayField::FirstToken => "首字",
            DisplayField::TotalTime => "总时间",
            DisplayField::Latency => "耗时 · [首字|总]",
            DisplayField::Completion => "补全 · 输出词元",
            DisplayField::Source => "来源 · 入口与主机",
            DisplayField::Error => "错误 · HTTP 状态码",
            DisplayField::Account => "连接标签",
            DisplayField::CreatedAt => "创建时间",
        }
    }
}

/// Ignore column names from newer versions without discarding the rest of the config.
fn deserialize_field_order<'de, D>(deserializer: D) -> Result<Vec<DisplayField>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let names = Vec::<String>::deserialize(deserializer)?;
    Ok(names
        .into_iter()
        .filter_map(|name| serde_json::from_value(serde_json::Value::String(name)).ok())
        .collect())
}

/// Split the legacy merged latency column into its two halves in place, so a
/// saved position carries over to the pair.
fn expand_legacy_latency(fields: &mut Vec<DisplayField>) {
    if !fields.contains(&DisplayField::Latency) {
        return;
    }
    let mut expanded = Vec::with_capacity(fields.len() + 1);
    for field in fields.drain(..) {
        let parts = if field == DisplayField::Latency {
            &DisplayField::LATENCY_PAIR[..]
        } else {
            std::slice::from_ref(&field)
        };
        for part in parts {
            if !expanded.contains(part) {
                expanded.push(*part);
            }
        }
    }
    *fields = expanded;
}

/// What is written to the encrypted blob: one gateway key per connection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Stored {
    pub accounts: Vec<StoredAccount>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StoredAccount {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

impl Stored {
    /// The stored gateway key for one connection, if any.
    pub fn key_for(&self, id: &str) -> Option<String> {
        self.accounts
            .iter()
            .find(|a| a.id == id)
            .and_then(|a| a.key.clone())
            .filter(|key| !key.is_empty())
    }

    /// Store a gateway key, creating the entry if needed. An empty key clears
    /// it instead.
    pub fn set_key(&mut self, id: &str, key: &str) {
        let entry = match self.accounts.iter_mut().find(|a| a.id == id) {
            Some(slot) => slot,
            None => {
                self.accounts.push(StoredAccount {
                    id: id.to_string(),
                    key: None,
                });
                self.accounts.last_mut().expect("just pushed")
            }
        };
        entry.key = (!key.is_empty()).then(|| key.to_string());
    }

    /// Forget one connection's secrets.
    pub fn forget_account(&mut self, id: &str) {
        self.accounts.retain(|a| a.id != id);
    }

    /// Whether anything worth encrypting is here.
    pub fn is_empty(&self) -> bool {
        self.accounts
            .iter()
            .all(|a| a.key.as_ref().map(|key| key.is_empty()).unwrap_or(true))
    }
}

/// Directory holding the config and the encrypted key blob.
///
/// `MAGPIE_PANEL_HOME` selects a profile; the old override remains compatible.
pub fn base_dir() -> PathBuf {
    if let Some(dir) = profile_override(
        std::env::var("MAGPIE_PANEL_HOME").ok().as_deref(),
        std::env::var("AH_PANEL_HOME").ok().as_deref(),
    ) {
        return dir;
    }
    let root = std::env::var("APPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    default_profile_dir(&root)
}

fn profile_override(current: Option<&str>, legacy: Option<&str>) -> Option<PathBuf> {
    current
        .filter(|s| !s.is_empty())
        .or_else(|| legacy.filter(|s| !s.is_empty()))
        .map(PathBuf::from)
}

fn default_profile_dir(root: &Path) -> PathBuf {
    let current = root.join("magpie-panel");
    let legacy = root.join("ah-panel");
    // Keep old profiles in place, including their DPAPI-encrypted keys. Only
    // existence is checked here; selecting a profile does not read its contents.
    if !current.join("config.json").is_file()
        && !current.join("credentials.bin").is_file()
        && (legacy.join("config.json").is_file() || legacy.join("credentials.bin").is_file())
    {
        legacy
    } else {
        current
    }
}

pub fn config_path() -> PathBuf {
    base_dir().join("config.json")
}

fn credentials_path_in(dir: &Path) -> PathBuf {
    dir.join("credentials.bin")
}

/// Outcome of a config load.
pub enum ConfigLoadStatus {
    Ok,
    Corrupt,
}

impl Config {
    /// Keep the existing two-flag format; bottom wins for conflicting old configs.
    pub fn window_level(&self) -> WindowLevel {
        if self.always_on_bottom {
            WindowLevel::Bottommost
        } else if self.always_on_top {
            WindowLevel::Topmost
        } else {
            WindowLevel::Normal
        }
    }

    pub fn set_window_level(&mut self, level: WindowLevel) {
        self.always_on_top = level == WindowLevel::Topmost;
        self.always_on_bottom = level == WindowLevel::Bottommost;
    }

    /// Load the config, reporting whether a corrupt file had to be discarded.
    pub fn load_with_status() -> (Config, ConfigLoadStatus) {
        match std::fs::read_to_string(config_path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (Config::default(), ConfigLoadStatus::Ok)
            }
            Err(_) => {
                warn!(
                    "配置文件存在但无法读取,回退默认配置: {}",
                    config_path().display()
                );
                (Config::default(), ConfigLoadStatus::Corrupt)
            }
            Ok(raw) => match serde_json::from_str::<Config>(&raw) {
                Ok(mut config) => {
                    if !config.font_size.is_finite()
                        || !(FONT_SIZE_MIN..=FONT_SIZE_MAX).contains(&config.font_size)
                    {
                        config.font_size = 12.5;
                    }
                    if !(OPACITY_MIN..=OPACITY_MAX).contains(&config.opacity) {
                        config.opacity = 100;
                    }
                    if config.period.trim().is_empty() {
                        config.period = "last:1h".into();
                    }
                    // Older configs predate the slower history cadence; the
                    // default in the struct is applied by serde, but a zero
                    // written by hand would poll history every second.
                    if config.history_seconds == 0 {
                        config.history_seconds = 15;
                    }
                    // A config written before the stream field existed lacks
                    // it; put it where it belongs, right after the status dot,
                    // instead of appending it to the far right.
                    if !config.field_order.contains(&DisplayField::Stream) {
                        config.field_order.insert(0, DisplayField::Stream);
                    }
                    // A config written before the latency split has one
                    // merged column; split it in place so both halves keep
                    // the old position, and carry a hidden merged column over
                    // to both halves.
                    expand_legacy_latency(&mut config.field_order);
                    expand_legacy_latency(&mut config.hidden_fields);
                    config.field_order = config.ordered_fields();
                    (config, ConfigLoadStatus::Ok)
                }
                Err(_) => {
                    warn!(
                        "配置文件损坏,已备份并回退默认配置: {}",
                        config_path().display()
                    );
                    preserve_corrupt(&config_path(), &raw);
                    (Config::default(), ConfigLoadStatus::Corrupt)
                }
            },
        }
    }

    pub fn load() -> Self {
        Self::load_with_status().0
    }

    /// Save, returning the underlying I/O error instead of swallowing it.
    pub fn try_save(&self) -> std::io::Result<()> {
        let dir = base_dir();
        std::fs::create_dir_all(&dir)?;
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(config_path(), json)?;
        Ok(())
    }

    pub fn save(&self) {
        if let Err(e) = self.try_save() {
            warn!("配置保存失败: {e}");
        }
    }

    /// Persist the encrypted key blob.
    pub fn store(&self, stored: &Stored) {
        store_in(&base_dir(), stored);
    }

    /// The saved connection with this id.
    pub fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == id)
    }

    /// Insert or replace a connection, keeping the list in arrival order.
    pub fn upsert_account(&mut self, account: Account) {
        match self.accounts.iter_mut().find(|a| a.id == account.id) {
            Some(slot) => *slot = account,
            None => self.accounts.push(account),
        }
    }

    /// Drop one connection's metadata.
    pub fn remove_account(&mut self, id: &str) {
        self.accounts.retain(|a| a.id != id);
        self.hidden_providers.retain(|entry| entry.account_id != id);
    }

    /// An id no connection is using.
    pub fn fresh_account_id(&self) -> String {
        let mut n = self.accounts.len() + 1;
        loop {
            let id = format!("a{n}");
            if self.account(&id).is_none() {
                return id;
            }
            n += 1;
        }
    }

    /// Whether one connection's provider is hidden from the merged list.
    pub fn hides_provider(&self, account_id: &str, provider: &str) -> bool {
        self.hidden_providers
            .iter()
            .any(|h| h.account_id == account_id && h.provider == provider)
    }

    /// Whether one provider is opted in to showing its account id. Matching is
    /// case-insensitive so a config entry survives wire casing changes.
    pub fn shows_provider_account(&self, provider: &str) -> bool {
        self.account_providers
            .iter()
            .any(|p| p.eq_ignore_ascii_case(provider))
    }

    /// Opt a provider in or out of showing its account id.
    pub fn toggle_account_provider(&mut self, provider: &str) {
        match self
            .account_providers
            .iter()
            .position(|p| p.eq_ignore_ascii_case(provider))
        {
            Some(index) => {
                self.account_providers.remove(index);
            }
            None => self.account_providers.push(provider.to_string()),
        }
    }

    /// Hide a provider, or show it again if it was already hidden.
    pub fn toggle_hidden_provider(&mut self, account_id: &str, provider: &str) {
        let entry = HiddenProvider {
            account_id: account_id.to_string(),
            provider: provider.to_string(),
        };
        match self.hidden_providers.iter().position(|h| *h == entry) {
            Some(index) => {
                self.hidden_providers.remove(index);
            }
            None => self.hidden_providers.push(entry),
        }
    }

    /// The prefixes one mapping names: comma separated, blanks dropped. The
    /// rule itself stays a single entry; only matching looks at the parts.
    fn alias_tokens(from: &str) -> impl Iterator<Item = &str> {
        from.split([',', '，'])
            .map(str::trim)
            .filter(|token| !token.is_empty())
    }

    /// Store a prefix list the same way it is matched: trimmed, comma joined,
    /// duplicates dropped (ignoring case).
    fn normalize_alias_from(from: &str) -> String {
        let mut kept: Vec<&str> = Vec::new();
        for token in Self::alias_tokens(from) {
            if !kept.iter().any(|other| other.eq_ignore_ascii_case(token)) {
                kept.push(token);
            }
        }
        kept.join(",")
    }

    /// The alias list one kind rewrites.
    pub fn aliases(&self, kind: AliasKind) -> &[NameAlias] {
        match kind {
            AliasKind::Model => &self.model_aliases,
            AliasKind::Provider => &self.provider_aliases,
            AliasKind::Agent => &self.agent_aliases,
        }
    }

    fn aliases_mut(&mut self, kind: AliasKind) -> &mut Vec<NameAlias> {
        match kind {
            AliasKind::Model => &mut self.model_aliases,
            AliasKind::Provider => &mut self.provider_aliases,
            AliasKind::Agent => &mut self.agent_aliases,
        }
    }

    /// Add an abbreviation, or update the short form of an existing `from`
    /// (compared case-insensitively) within one kind. A comma-separated `from`
    /// stays one rule that matches any of its prefixes.
    pub fn upsert_alias(&mut self, kind: AliasKind, from: &str, to: &str) {
        let from = Self::normalize_alias_from(from);
        if from.is_empty() {
            return;
        }
        let key = from.to_lowercase();
        let aliases = self.aliases_mut(kind);
        match aliases.iter_mut().find(|a| a.from.to_lowercase() == key) {
            Some(slot) => slot.to = to.to_string(),
            None => aliases.push(NameAlias {
                from,
                to: to.to_string(),
                ..NameAlias::default()
            }),
        }
    }

    /// Add or update a mapping together with the icon it wears. An empty
    /// `logo` clears the icon; there is no built-in mark. Used by every kind.
    pub fn upsert_alias_with_logo(
        &mut self,
        kind: AliasKind,
        from: &str,
        to: &str,
        logo: &str,
        logo_bg: &str,
    ) {
        let from = Self::normalize_alias_from(from);
        if from.is_empty() {
            return;
        }
        let key = from.to_lowercase();
        let aliases = self.aliases_mut(kind);
        match aliases.iter_mut().find(|a| a.from.to_lowercase() == key) {
            Some(slot) => {
                slot.to = to.to_string();
                slot.logo = logo.to_string();
                slot.logo_bg = logo_bg.to_string();
            }
            None => aliases.push(NameAlias {
                from,
                to: to.to_string(),
                logo: logo.to_string(),
                logo_bg: logo_bg.to_string(),
            }),
        }
    }

    /// The icon a raw name wears for one kind: the first matching mapping that
    /// names an image. Matching happens before display aliases run, so renaming
    /// a name does not remove its icon.
    pub fn alias_logo(&self, kind: AliasKind, raw: &str) -> Option<Arc<ModelLogo>> {
        self.aliases(kind).iter().find_map(|alias| {
            let source = alias.logo.trim();
            if source.is_empty() || !Self::alias_tokens(&alias.from).any(|t| contains_ci(raw, t)) {
                return None;
            }
            Some(Arc::new(ModelLogo {
                source: source.to_string(),
                bg: parse_logo_bg(&alias.logo_bg),
            }))
        })
    }

    /// Drop every entry of one kind whose `from` matches `from`, ignoring case.
    /// Used when an edited entry is saved under a different prefix.
    pub fn remove_alias_from(&mut self, kind: AliasKind, from: &str) {
        let key = Self::normalize_alias_from(from).to_lowercase();
        self.aliases_mut(kind)
            .retain(|alias| alias.from.to_lowercase() != key);
    }

    /// Drop the abbreviation at `index` of one kind.
    pub fn remove_alias(&mut self, kind: AliasKind, index: usize) {
        let aliases = self.aliases_mut(kind);
        if index < aliases.len() {
            aliases.remove(index);
        }
    }

    /// Preserve saved positions, discard duplicates/legacy fields and append new columns.
    pub fn ordered_fields(&self) -> Vec<DisplayField> {
        let mut fields = Vec::with_capacity(DisplayField::ALL.len());
        for field in self.field_order.iter().chain(DisplayField::ALL.iter()) {
            if DisplayField::ALL.contains(field) && !fields.contains(field) {
                fields.push(*field);
            }
        }
        Self::pair_latency_halves(&mut fields);
        fields
    }

    /// The latency halves share one slot: keep them adjacent, first token
    /// before total time, wherever the saved order put either one.
    fn pair_latency_halves(fields: &mut Vec<DisplayField>) {
        let Some(position) = fields.iter().position(|field| field.is_latency_half()) else {
            return;
        };
        let slot = fields[..position]
            .iter()
            .filter(|field| !field.is_latency_half())
            .count();
        fields.retain(|field| !field.is_latency_half());
        fields.insert(slot, DisplayField::FirstToken);
        fields.insert(slot + 1, DisplayField::TotalTime);
    }

    /// Columns as movable slots; the two latency halves share one slot.
    fn field_slots(&self) -> Vec<Vec<DisplayField>> {
        let mut slots: Vec<Vec<DisplayField>> = Vec::new();
        for field in self.ordered_fields() {
            let joins = slots
                .last()
                .is_some_and(|slot| field.is_latency_half() && slot[0].is_latency_half());
            if joins {
                slots.last_mut().expect("just checked").push(field);
            } else {
                slots.push(vec![field]);
            }
        }
        slots
    }

    /// Move one column a single step, including when it is hidden. The two
    /// latency halves move together, and a neighbour crossing them crosses
    /// the whole pair, so the pair never gets split.
    pub fn move_field(&mut self, field: DisplayField, offset: isize) -> bool {
        if !matches!(offset, -1 | 1) {
            return false;
        }
        let mut slots = self.field_slots();
        let Some(index) = slots.iter().position(|slot| slot.contains(&field)) else {
            return false;
        };
        let Some(target) = index
            .checked_add_signed(offset)
            .filter(|target| *target < slots.len())
        else {
            return false;
        };
        slots.swap(index, target);
        self.field_order = slots.into_iter().flatten().collect();
        true
    }

    /// Whether moving this column one step would change the order. Either
    /// latency half stands for the pair.
    pub fn can_move_field(&self, field: DisplayField, offset: isize) -> bool {
        if !matches!(offset, -1 | 1) {
            return false;
        }
        let slots = self.field_slots();
        slots
            .iter()
            .position(|slot| slot.contains(&field))
            .and_then(|index| index.checked_add_signed(offset))
            .is_some_and(|target| target < slots.len())
    }

    pub fn reset_field_order(&mut self) {
        self.field_order = DisplayField::ALL.to_vec();
    }

    /// Whether the table shows this column.
    pub fn shows(&self, field: DisplayField) -> bool {
        !self.hidden_fields.contains(&field)
    }

    /// Switch a column off, or back on.
    pub fn toggle_field(&mut self, field: DisplayField) {
        match self.hidden_fields.iter().position(|f| *f == field) {
            Some(index) => {
                self.hidden_fields.remove(index);
            }
            None => self.hidden_fields.push(field),
        }
    }

    /// Show every column again.
    pub fn show_all_fields(&mut self) {
        self.hidden_fields.clear();
    }
}

/// The host part of an endpoint URL, for naming a connection the user has not
/// named themselves.
pub fn endpoint_host(endpoint: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    let after_scheme = trimmed.split("://").last().unwrap_or(trimmed);
    let host = after_scheme.split('/').next().unwrap_or(after_scheme);
    if host.is_empty() {
        trimmed.to_string()
    } else {
        host.to_string()
    }
}

/// Keep a byte-for-byte copy of a config file we failed to parse.
fn preserve_corrupt(path: &Path, raw: &str) {
    let corrupt_path = path.with_extension("json.corrupt");
    let target = if corrupt_path.exists() {
        path.with_extension(format!("json.corrupt.{}", unix_now()))
    } else {
        corrupt_path
    };

    if std::fs::rename(path, &target).is_ok() {
        warn!("已备份损坏的配置文件到: {}", target.display());
        return;
    }
    if std::fs::write(&target, raw.as_bytes()).is_ok() {
        warn!("已备份损坏的配置文件到: {}", target.display());
        let _ = std::fs::remove_file(path);
        return;
    }
    warn!("无法备份损坏的配置文件(字节已丢失): {}", path.display());
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Write the key blob into `dir`, or clear what is there when nothing is left.
fn store_in(dir: &Path, stored: &Stored) {
    if stored.is_empty() {
        clear_stored_in(dir);
        return;
    }
    let Ok(plain) = serde_json::to_vec(stored) else {
        return;
    };
    let Some(blob) = dpapi::protect(&plain) else {
        // 绝对不能把明文网关密钥落到磁盘，因此直接放弃写入。
        warn!("密钥加密(DPAPI)失败,未写入凭据文件");
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        warn!("无法创建凭据目录,未写入凭据: {}", dir.display());
        return;
    }
    if let Err(e) = std::fs::write(credentials_path_in(dir), blob) {
        warn!("凭据文件写入失败: {e}");
    }
}

/// Read a gateway key from the configured environment variable, if it is set
/// and non-empty. Checked before the stored blob so an environment override
/// always wins.
pub fn key_from_env(var: &str) -> Option<String> {
    let name = var.trim();
    if name.is_empty() {
        return None;
    }
    let value = std::env::var(name).ok()?;
    let trimmed = value.trim().trim_start_matches("Bearer ").trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Decrypt the stored record. `None` covers "nothing stored" and "unreadable".
pub fn load_stored() -> Option<Stored> {
    read_stored_in(&base_dir())
}

fn read_stored_in(dir: &Path) -> Option<Stored> {
    let blob = std::fs::read(credentials_path_in(dir)).ok()?;
    let plain = match dpapi::unprotect(&blob) {
        Some(p) => p,
        None => {
            warn!("凭据解密(DPAPI)失败,忽略已保存凭据");
            return None;
        }
    };
    match serde_json::from_slice(&plain) {
        Ok(s) => Some(s),
        Err(_) => {
            warn!("凭据文件内容无法解析,忽略已保存凭据");
            None
        }
    }
}

/// Forget the stored gateway keys. Deliberately does not touch `config.json`.
pub fn clear_stored() {
    clear_stored_in(&base_dir());
}

fn clear_stored_in(dir: &Path) {
    let _ = std::fs::remove_file(credentials_path_in(dir));
}

/// Smallest window the panel allows, in device pixels.
pub fn min_window_size(scale: f32) -> (i32, i32) {
    (
        // Never narrower than the header's controls, so the auto-fit can
        // shrink to the table's columns without leaving a blank strip.
        crate::ui::layout::device_px(crate::ui::panel::MIN_LOGICAL_WIDTH as i32, scale),
        // The header plus one row: enough for the empty-list placeholder and
        // the short height an empty list collapses to.
        crate::ui::layout::height_for_rows(1, scale),
    )
}

/// Bring the window back on screen if a display change orphaned it, shrinking it
/// to fit the work area when the display got smaller.
pub fn clamp_to_virtual_screen(
    state: WindowState,
    screen: (i32, i32, i32, i32),
    scale: f32,
) -> WindowState {
    let (left, top, right, bottom) = screen;
    let (min_w, min_h) = min_window_size(scale);
    let width = state.width.clamp(min_w, (right - left).max(min_w));
    let height = state.height.clamp(min_h, (bottom - top).max(min_h));
    let x = state.x.clamp(left, (right - width).max(left));
    let y = state.y.clamp(top, (bottom - height).max(top));
    WindowState {
        x,
        y,
        width,
        height,
    }
}

/// Minimal DPAPI wrapper: current-user scope, no UI prompts.
mod dpapi {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows::core::PCWSTR;

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    fn take(out: CRYPT_INTEGER_BLOB) -> Option<Vec<u8>> {
        if out.pbData.is_null() {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        }
        Some(bytes)
    }

    pub fn protect(plain: &[u8]) -> Option<Vec<u8>> {
        unsafe {
            let input = blob(plain);
            let mut out = CRYPT_INTEGER_BLOB::default();
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .ok()?;
            take(out)
        }
    }

    pub fn unprotect(blob_bytes: &[u8]) -> Option<Vec<u8>> {
        unsafe {
            let input = blob(blob_bytes);
            let mut out = CRYPT_INTEGER_BLOB::default();
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .ok()?;
            take(out)
        }
    }
}

#[cfg(test)]
#[path = "tests/config.rs"]
mod tests;
