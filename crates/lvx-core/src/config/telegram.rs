//! Messages to Telegram chats through a bot: which events send them, the
//! text (with `{variables}` of the programme and the event) and an
//! optional picture made by the card constructor.

use serde::{Deserialize, Serialize};

fn yes() -> bool {
    true
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TelegramConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Bot token from @BotFather.
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub chats: Vec<TelegramChat>,
    #[serde(default)]
    pub rules: Vec<TelegramRule>,
}

impl TelegramConfig {
    pub fn is_empty(&self) -> bool {
        *self == TelegramConfig::default()
    }

    /// Ready to send: switched on, with a token and somewhere to send to.
    pub fn active(&self) -> bool {
        self.enabled && !self.token.trim().is_empty() && !self.chats.is_empty()
    }

    /// Chat ids a rule sends to (its own choice, or every chat).
    pub fn targets<'a>(&'a self, rule: &'a TelegramRule) -> impl Iterator<Item = &'a TelegramChat> + 'a {
        self.chats.iter().filter(move |c| rule.chats.is_empty() || rule.chats.contains(&c.id))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TelegramChat {
    /// Numeric chat id (`-100…` for channels and groups) or `@channelname`.
    pub id: String,
    /// Shown in the settings.
    #[serde(default)]
    pub name: String,
}

/// What makes a message go out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelegramTrigger {
    /// A new programme (block) began.
    #[default]
    ProgramStarted,
    /// Any item began (every clip, jingle and ad).
    ItemStarted,
    /// Minutes before the next programme (`lead_min`).
    BeforeProgram,
    /// The broadcast started.
    AirStarted,
    /// The broadcast stopped.
    AirStopped,
    /// The encoder failed (the air is down).
    EncoderDown,
    /// The encoder runs again.
    EncoderRestored,
    /// Silence, black or a frozen picture on air.
    SignalProblem,
    /// Any critical event.
    Critical,
    /// Only by hand (test button, API).
    Manual,
}

impl TelegramTrigger {
    pub const ALL: [TelegramTrigger; 10] = [
        TelegramTrigger::ProgramStarted,
        TelegramTrigger::ItemStarted,
        TelegramTrigger::BeforeProgram,
        TelegramTrigger::AirStarted,
        TelegramTrigger::AirStopped,
        TelegramTrigger::EncoderDown,
        TelegramTrigger::EncoderRestored,
        TelegramTrigger::SignalProblem,
        TelegramTrigger::Critical,
        TelegramTrigger::Manual,
    ];

    pub fn id(self) -> &'static str {
        match self {
            TelegramTrigger::ProgramStarted => "program_started",
            TelegramTrigger::ItemStarted => "item_started",
            TelegramTrigger::BeforeProgram => "before_program",
            TelegramTrigger::AirStarted => "air_started",
            TelegramTrigger::AirStopped => "air_stopped",
            TelegramTrigger::EncoderDown => "encoder_down",
            TelegramTrigger::EncoderRestored => "encoder_restored",
            TelegramTrigger::SignalProblem => "signal_problem",
            TelegramTrigger::Critical => "critical",
            TelegramTrigger::Manual => "manual",
        }
    }

    pub fn from_id(id: &str) -> Option<TelegramTrigger> {
        TelegramTrigger::ALL.into_iter().find(|t| t.id() == id)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelegramRule {
    pub id: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub trigger: TelegramTrigger,
    /// `BeforeProgram`: minutes ahead.
    #[serde(default = "default_lead")]
    pub lead_min: u32,
    /// Chat ids; empty = every chat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chats: Vec<String>,
    /// Message text (or picture caption); `{title}`, `{next_title}`,
    /// `{channel}`, `{event}`, `{time}`… are filled in.
    #[serde(default)]
    pub text: String,
    /// Telegram HTML markup in the text (`<b>`, `<i>`, `<a href>`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub html: bool,
    /// Delivered without a sound.
    #[serde(default, skip_serializing_if = "is_false")]
    pub silent: bool,
    /// Not sent again sooner than this, seconds (0 = every time).
    #[serde(default)]
    pub cooldown_s: u32,
    /// Picture sent with the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<TelegramCard>,
}

fn default_lead() -> u32 {
    5
}

impl Default for TelegramRule {
    fn default() -> Self {
        TelegramRule {
            id: String::new(),
            enabled: true,
            trigger: TelegramTrigger::default(),
            lead_min: default_lead(),
            chats: vec![],
            text: "▶ {channel}: в эфире «{title}»".into(),
            html: false,
            silent: false,
            cooldown_s: 0,
            card: None,
        }
    }
}

/// The picture constructor: a canvas with layers drawn in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelegramCard {
    #[serde(default = "card_w")]
    pub width: u32,
    #[serde(default = "card_h")]
    pub height: u32,
    /// Background colour (`#RRGGBB[AA]`).
    #[serde(default = "card_bg")]
    pub background: String,
    #[serde(default)]
    pub layers: Vec<CardLayer>,
}

fn card_w() -> u32 {
    1280
}
fn card_h() -> u32 {
    720
}
fn card_bg() -> String {
    "#101828".into()
}

impl Default for TelegramCard {
    fn default() -> Self {
        TelegramCard {
            width: card_w(),
            height: card_h(),
            background: card_bg(),
            layers: vec![
                CardLayer { kind: CardLayerKind::Frame, x: 0.0, y: 0.0, ..Default::default() },
                CardLayer {
                    kind: CardLayerKind::Rect,
                    x: 0.0,
                    y: 520.0,
                    w: 1280.0,
                    h: 200.0,
                    color: "#000000B0".into(),
                    ..Default::default()
                },
                CardLayer {
                    kind: CardLayerKind::Text,
                    text: "СЕЙЧАС В ЭФИРЕ".into(),
                    x: 48.0,
                    y: 548.0,
                    size: 32.0,
                    color: "#4FC3F7".into(),
                    bold: true,
                    ..Default::default()
                },
                CardLayer {
                    kind: CardLayerKind::Text,
                    text: "{title}".into(),
                    x: 48.0,
                    y: 596.0,
                    size: 64.0,
                    bold: true,
                    ..Default::default()
                },
                CardLayer {
                    kind: CardLayerKind::Text,
                    text: "{channel} · {time}".into(),
                    x: 1232.0,
                    y: 548.0,
                    size: 32.0,
                    align: CardAlign::Right,
                    color: "#FFFFFFB0".into(),
                    ..Default::default()
                },
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardLayerKind {
    /// Text with `{variables}`.
    #[default]
    Text,
    /// A picture file (logo, background).
    Image,
    /// A filled rectangle.
    Rect,
    /// The current frame of the broadcast, fitted into `w`×`h` (whole card
    /// when 0).
    Frame,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// One layer of the card. Sizes in pixels of the card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CardLayer {
    #[serde(default)]
    pub kind: CardLayerKind,
    #[serde(default)]
    pub text: String,
    /// Image layers: file of the project (or absolute path).
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    /// Width / height (0 = natural size or whole card).
    #[serde(default)]
    pub w: f32,
    #[serde(default)]
    pub h: f32,
    /// Font size of text layers.
    #[serde(default = "layer_size")]
    pub size: f32,
    /// Text or fill colour.
    #[serde(default = "layer_color")]
    pub color: String,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub align: CardAlign,
    #[serde(default)]
    pub radius: f32,
    #[serde(default)]
    pub font: Option<String>,
    /// Not drawn (kept in the list).
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
    /// 0 … 1.
    #[serde(default = "full", skip_serializing_if = "is_full")]
    pub opacity: f32,
}

fn full() -> f32 {
    1.0
}
fn is_full(v: &f32) -> bool {
    *v >= 1.0
}

fn layer_size() -> f32 {
    48.0
}
fn layer_color() -> String {
    "#FFFFFF".into()
}

impl Default for CardLayer {
    fn default() -> Self {
        CardLayer {
            kind: CardLayerKind::Text,
            text: String::new(),
            path: String::new(),
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            size: layer_size(),
            color: layer_color(),
            bold: false,
            align: CardAlign::Left,
            radius: 0.0,
            font: None,
            hidden: false,
            opacity: 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_picks_targets() {
        let cfg = TelegramConfig {
            enabled: true,
            token: "1:abc".into(),
            chats: vec![TelegramChat { id: "1".into(), name: "a".into() }, TelegramChat { id: "@b".into(), name: "b".into() }],
            rules: vec![TelegramRule { id: "r".into(), card: Some(TelegramCard::default()), ..Default::default() }],
        };
        let s = toml::to_string(&cfg).unwrap();
        let back: TelegramConfig = toml::from_str(&s).unwrap();
        assert_eq!(back, cfg);
        assert!(cfg.active());
        assert_eq!(cfg.targets(&cfg.rules[0]).count(), 2);
        let only = TelegramRule { chats: vec!["@b".into()], ..Default::default() };
        assert_eq!(cfg.targets(&only).map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["@b"]);
        assert_eq!(TelegramTrigger::from_id("encoder_down"), Some(TelegramTrigger::EncoderDown));
    }
}
