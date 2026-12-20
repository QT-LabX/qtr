use std::io::{self, IsTerminal, Write};
use std::mem::MaybeUninit;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::config::{Config, MilestoneConfig};
use crate::limits::{QuotaBucket, QuotaInfo};
use crate::providers::DetectedCli;
use crate::sanitize::sanitize_and_truncate;
use crate::skills::{LocalSkillSearchHit, MAX_SKILL_BYTES, OnlineSkillHit};
use crate::state::Checkpoint;

/// Minimum supported layout width (prevents crushed borders in tiny split panes).
pub const MIN_UI_WIDTH: usize = 52;
/// Width below which cards switch to compact stacked layout.
pub const COMPACT_BREAKPOINT: usize = 78;
/// Width above which layout switches to wide presentation (clamped at `MAX_UI_WIDTH`).
pub const WIDE_BREAKPOINT: usize = 104;
/// Maximum readable card width (prevents unreadable stretching on ultrawide monitors).
pub const MAX_UI_WIDTH: usize = 108;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutTier {
    Compact,
    Standard,
    Wide,
}

pub fn clamp_term_width(cols: usize) -> usize {
    cols.clamp(MIN_UI_WIDTH, MAX_UI_WIDTH)
}

fn detect_term_width(is_tty: bool) -> usize {
    let ioctl_cols = if is_tty {
        let mut ws = MaybeUninit::<libc::winsize>::zeroed();
        let rc = unsafe {
            libc::ioctl(
                std::io::stdout().as_raw_fd(),
                libc::TIOCGWINSZ,
                ws.as_mut_ptr(),
            )
        };
        if rc == 0 {
            let c = unsafe { ws.assume_init() }.ws_col as usize;
            (c >= 20).then_some(c)
        } else {
            None
        }
    } else {
        None
    };
    let raw = ioctl_cols
        .or_else(|| {
            std::env::var("COLUMNS")
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&w| w >= 20)
        })
        .unwrap_or(96);
    clamp_term_width(raw)
}

// QT LabX Official Brand & Calm High-Contrast Terminal Palette
const RGB_WHITE: (u8, u8, u8) = (255, 255, 255); // #FFFFFF pure white (wordmark & card titles)
const RGB_FG: (u8, u8, u8) = (238, 238, 242); // #EEEEF2 soft off-white primary text
const RGB_MUTED: (u8, u8, u8) = (176, 176, 186); // #B0B0BA calm readable descriptions
const RGB_DIM: (u8, u8, u8) = (132, 132, 144); // #848490 readable subtle metadata
const RGB_BORDER: (u8, u8, u8) = (92, 92, 102); // #5C5C66 crisp neutral slate border
const RGB_BRAND: (u8, u8, u8) = (239, 35, 41); // #EF2329 QT LabX signature crimson
const RGB_BRAND_GRAD: [(u8, u8, u8); 5] = [
    (255, 42, 48), // top highlight crimson
    (235, 30, 36), // vivid QT LabX red
    (204, 22, 28), // mid ruby
    (164, 17, 22), // deep crimson
    (124, 13, 18), // dark base ruby
];
const RGB_CODEX: (u8, u8, u8) = (56, 189, 248); // #38BDF8 sky cyan (Codex Lead)
const RGB_AGY_LEAD: (u8, u8, u8) = (167, 139, 250); // #A78BFA iris violet (AGY Lead)
const RGB_AGY: (u8, u8, u8) = (52, 211, 153); // #34D399 emerald (AGY Dev / Live / OK)
const RGB_AMBER: (u8, u8, u8) = (251, 191, 36); // #FBBF24 warm amber (Rust / Warn)
const RGB_RED: (u8, u8, u8) = (255, 77, 79); // #FF4D4F error / critical

const LOGO_QT_LAB: [&str; 5] = [
    " ▄█████▄  ██████   ██                 ",
    "██▀   ▀██   ██     ██     ▄▄▄▄  ██    ",
    "██     ██   ██     ██     ▀▀ ██ ████▄ ",
    "██   ▄ ██   ██     ██    ▄█████ ██  ██",
    " ▀████▀█▄   ██     █████ ▀█████ ████▀ ",
];

const LOGO_X_CIRCUIT: [&str; 5] = [
    "╲╲ ╲   ╱ ╱╱",
    " ╲╲ ╲ ╱ ╱╱ ",
    "  ═╲ ╳ ╱═  ",
    " ╱╱ ╱ ╲ ╲╲ ",
    "╱╱ ╱   ╲ ╲╲",
];

#[derive(Debug, Clone, Copy)]
pub struct Ui {
    pub color: bool,
    pub term_width: usize,
}

#[derive(Debug, Clone)]
pub struct AgentMeterCard {
    pub title: String,
    pub subtitle: String,
    pub accent: AgentAccent,
    pub calls_used: u32,
    pub calls_cap: Option<u32>,
    pub tokens_reported: Option<u64>,
    pub tokens_cap: Option<u64>,
    pub quota: Option<QuotaInfo>,
    pub quota_hint: String,
}

#[derive(Debug, Clone, Copy)]
pub enum AgentAccent {
    Codex,
    AgyLead,
    Agy,
}

#[derive(Debug, Clone, Copy)]
pub enum AgentRole {
    Codex,
    AgyLead,
    Agy,
    Rust,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentVisualState {
    Queued,
    Running,
    DoneOk,
    Timeout,
    Failed,
}

impl Ui {
    pub fn auto(no_color: bool) -> Self {
        let env_no_color = std::env::var_os("NO_COLOR").is_some();
        let is_tty = std::io::stdout().is_terminal();
        let term_width = detect_term_width(is_tty);
        Self {
            color: !no_color && !env_no_color && is_tty,
            term_width,
        }
    }

    /// Re-reads current terminal dimensions (`TIOCGWINSZ` / `COLUMNS`) so resizing the
    /// terminal window mid-session immediately adapts cards, tables, and rules.
    pub fn refresh_width(&mut self) {
        let is_tty = std::io::stdout().is_terminal();
        if is_tty {
            self.term_width = detect_term_width(true);
        }
    }

    pub fn layout_tier(&self) -> LayoutTier {
        if self.term_width < COMPACT_BREAKPOINT {
            LayoutTier::Compact
        } else if self.term_width <= WIDE_BREAKPOINT {
            LayoutTier::Standard
        } else {
            LayoutTier::Wide
        }
    }

    fn rgb(&self, (r, g, b): (u8, u8, u8), text: &str, bold: bool) -> String {
        if !self.color {
            return text.to_string();
        }
        if bold {
            format!("\x1b[1;38;2;{r};{g};{b}m{text}\x1b[0m")
        } else {
            format!("\x1b[38;2;{r};{g};{b}m{text}\x1b[0m")
        }
    }

    pub fn white(&self, text: &str) -> String {
        self.rgb(RGB_WHITE, text, true)
    }
    pub fn fg(&self, text: &str) -> String {
        self.rgb(RGB_FG, text, false)
    }
    pub fn bold(&self, text: &str) -> String {
        self.rgb(RGB_FG, text, true)
    }
    pub fn muted(&self, text: &str) -> String {
        self.rgb(RGB_MUTED, text, false)
    }
    pub fn dim(&self, text: &str) -> String {
        self.rgb(RGB_DIM, text, false)
    }
    pub fn border(&self, text: &str) -> String {
        self.rgb(RGB_BORDER, text, false)
    }
    pub fn brand(&self, text: &str) -> String {
        self.rgb(RGB_BRAND, text, true)
    }
    pub fn brand_wordmark(&self) -> String {
        format!("{}{}", self.white("QT Lab"), self.brand("X"))
    }
    pub fn codex(&self, text: &str) -> String {
        self.rgb(RGB_CODEX, text, true)
    }
    pub fn agy(&self, text: &str) -> String {
        self.rgb(RGB_AGY, text, true)
    }
    pub fn amber(&self, text: &str) -> String {
        self.rgb(RGB_AMBER, text, true)
    }
    pub fn agy_lead(&self, text: &str) -> String {
        self.rgb(RGB_AGY_LEAD, text, true)
    }
    pub fn red(&self, text: &str) -> String {
        self.rgb(RGB_RED, text, true)
    }

    /// Flagship unified QT LabX startup hero + session cockpit card.
    /// Responsive across 3 tiers: side-by-side circuit-X logo (wide/standard), stacked logo (medium),
    /// and sleek single-line compact brand header (narrow split panes >= 52 cols).
    pub fn startup_hero_card(
        &self,
        mode_label: &str,
        tone: Tone,
        engine_mode: &str,
        meta: &[(&str, String)],
    ) {
        let inner = self.term_width.saturating_sub(4);
        let pill = self.status_pill(mode_label, tone);
        let eng_badge = if engine_mode == "agy-solo" {
            self.agy_lead("AGY-SOLO")
        } else if engine_mode == "dual" {
            self.codex("DUAL RELAY")
        } else if let Some(pair) = engine_mode.strip_prefix("dual:") {
            self.codex(&format!("DUAL · {}", pair.to_uppercase()))
        } else {
            self.amber("SAVED-PLAN")
        };

        let mut lines = Vec::new();
        lines.push(String::new());

        if inner >= 86 {
            let right_panel = [
                format!("{}  {}", self.white("QTR"), self.brand("v0.4.0")),
                self.muted("Multi-Engine AI Coordinator"),
                self.brand_rule(28),
                pill.clone(),
                format!(
                    "{} {}  {}  {eng_badge}",
                    self.dim("Built by"),
                    self.brand_wordmark(),
                    self.dim("·")
                ),
            ];
            for i in 0..5 {
                let left_qt = self.rgb(RGB_WHITE, LOGO_QT_LAB[i], true);
                let left_x = self.rgb(RGB_BRAND_GRAD[i], LOGO_X_CIRCUIT[i], true);
                lines.push(format!("  {left_qt} {left_x}    {}", right_panel[i]));
            }
        } else if inner >= 56 {
            for i in 0..5 {
                let left_qt = self.rgb(RGB_WHITE, LOGO_QT_LAB[i], true);
                let left_x = self.rgb(RGB_BRAND_GRAD[i], LOGO_X_CIRCUIT[i], true);
                lines.push(format!("  {left_qt} {left_x}"));
            }
            lines.push(String::new());
            lines.push(format!(
                "  {} {}  {pill}  {eng_badge}",
                self.white("QTR"),
                self.brand("v0.4.0"),
            ));
        } else {
            // Compact split-pane layout (< 60 cols total): crisp 2-line brand header, zero wrap!
            lines.push(format!(
                "  {} {}  {} {}",
                self.brand("◆"),
                self.brand_wordmark(),
                self.white("QTR"),
                self.brand("v0.4.0")
            ));
            lines.push(format!("  {pill}  {eng_badge}"));
        }
        lines.push(String::new());
        lines.push(self.brand_rule(inner));
        let key_w = if inner < 60 { 8 } else { 10 };
        for (k, v) in meta {
            let key = self.dim(&format!(
                "{:<width$}",
                truncate_chars(k, key_w),
                width = key_w
            ));
            let val_budget = inner.saturating_sub(key_w + 1);
            let val = self.fg(&truncate_chars(v, val_budget));
            lines.push(format!("{key} {val}"));
        }

        // Exact-width top border: `╭━━` (3) + tag + fill + right_label + `╮` (1) == inner + 4
        let tag = format!(" {} ", self.brand_wordmark());
        let right_label = format!(" {} ", self.dim("qtlabx.com"));
        let fill =
            (inner + 4).saturating_sub(3 + visible_len(&tag) + visible_len(&right_label) + 1);
        let top = format!(
            "{}{tag}{}{right_label}{}",
            self.rgb(RGB_BRAND, "╭━━", false),
            self.rgb(RGB_BORDER, &"─".repeat(fill), false),
            self.rgb(RGB_BORDER, "╮", false)
        );
        println!("\n{top}");
        for line in &lines {
            println!(
                "{} {} {}",
                self.rgb(RGB_BORDER, "│", false),
                pad_visible(line, inner),
                self.rgb(RGB_BORDER, "│", false)
            );
        }
        println!(
            "{}{}{}",
            self.rgb(RGB_BORDER, "╰", false),
            self.rgb(RGB_BORDER, &"─".repeat(inner + 2), false),
            self.rgb(RGB_BORDER, "╯", false)
        );
    }

    fn brand_rule(&self, width: usize) -> String {
        let accent = (width / 3).max(4).min(width);
        let rest = width.saturating_sub(accent);
        format!(
            "{}{}",
            self.rgb(RGB_BRAND, &"━".repeat(accent), false),
            self.rgb(RGB_BORDER, &"─".repeat(rest), false)
        )
    }

    pub fn status_pill(&self, label: &str, tone: Tone) -> String {
        let dot = match tone {
            Tone::Ok => "●",
            Tone::Info => "◆",
            Tone::Warn => "◐",
            Tone::Err => "✕",
        };
        let raw = format!("[ {dot} {label} ]");
        match tone {
            Tone::Ok => self.agy(&raw),
            Tone::Info => self.codex(&raw),
            Tone::Warn => self.amber(&raw),
            Tone::Err => self.red(&raw),
        }
    }

    /// Clean, spacious header card with QT LabX signature mark, mode pill, and aligned metadata.
    pub fn header(&self, mode: &str, tone: Tone, meta: &[(&str, String)]) {
        let inner = self.term_width.saturating_sub(4);
        let full_brand = format!(
            "{} {}  {}  {}",
            self.brand("◆"),
            self.white("QTR"),
            self.brand_wordmark(),
            self.muted("Relay · Multi-Engine Coordinator")
        );
        let compact_brand = format!(
            "{} {}  {}",
            self.brand("◆"),
            self.white("QTR"),
            self.brand_wordmark()
        );
        let pill = self.status_pill(mode, tone);
        let mut lines = Vec::new();
        if visible_len(&full_brand) + 2 + visible_len(&pill) <= inner {
            let gap = inner.saturating_sub(visible_len(&full_brand) + visible_len(&pill));
            lines.push(format!("{full_brand}{}{pill}", " ".repeat(gap)));
        } else if visible_len(&compact_brand) + 2 + visible_len(&pill) <= inner {
            let gap = inner.saturating_sub(visible_len(&compact_brand) + visible_len(&pill));
            lines.push(format!("{compact_brand}{}{pill}", " ".repeat(gap)));
        } else {
            lines.push(compact_brand);
            lines.push(pill);
        }
        lines.push(self.brand_rule(inner));
        let key_w = if inner < 60 { 8 } else { 10 };
        for (k, v) in meta {
            let key = self.dim(&format!(
                "{:<width$}",
                truncate_chars(k, key_w),
                width = key_w
            ));
            let val_budget = inner.saturating_sub(key_w + 1);
            let val = self.fg(&truncate_chars(v, val_budget));
            lines.push(format!("{key} {val}"));
        }
        let accent = match tone {
            Tone::Ok => RGB_BORDER,
            Tone::Info => RGB_BORDER,
            Tone::Warn => RGB_AMBER,
            Tone::Err => RGB_RED,
        };
        self.render_box(None, &lines, inner, accent);
    }

    /// Legacy banner helper preserved for concise cards.
    pub fn banner(&self, title: &str, lines: &[String]) {
        let tone = if title.contains("DRY RUN") {
            Tone::Warn
        } else if title.contains("LIVE") {
            Tone::Ok
        } else {
            Tone::Info
        };
        let meta: Vec<(&str, String)> = lines
            .iter()
            .map(|line| {
                if let Some((k, v)) = line.split_once(':') {
                    (k.trim(), v.trim().to_string())
                } else {
                    ("", line.clone())
                }
            })
            .collect();
        let mode_label = title.split('·').nth(1).unwrap_or(title).trim();
        self.header(mode_label, tone, &meta);
    }

    /// Side-by-side Lead + Dev budget/quota dashboard (auto-stacks on narrow terminals).
    pub fn limits_panel(&self, left: &AgentMeterCard, right: &AgentMeterCard) {
        let total = self.term_width;
        if total >= 82 {
            let gap = 2;
            let card_outer = (total - gap) / 2;
            let inner = card_outer.saturating_sub(4);
            let left_box = self.build_meter_card_lines(left, inner);
            let right_box = self.build_meter_card_lines(right, inner);
            let max_h = left_box.len().max(right_box.len());
            println!();
            for i in 0..max_h {
                let l = left_box
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| " ".repeat(card_outer));
                let r = right_box
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| " ".repeat(card_outer));
                println!("{l}{}{r}", " ".repeat(gap));
            }
        } else {
            let inner = total.saturating_sub(4);
            for line in self.build_meter_card_lines(left, inner) {
                println!("{line}");
            }
            for line in self.build_meter_card_lines(right, inner) {
                println!("{line}");
            }
        }
    }

    fn build_meter_card_lines(&self, card: &AgentMeterCard, inner: usize) -> Vec<String> {
        let accent_rgb = match card.accent {
            AgentAccent::Codex => RGB_CODEX,
            AgentAccent::AgyLead => RGB_AGY_LEAD,
            AgentAccent::Agy => RGB_AGY,
        };
        let title_str = format!(" {} · {} ", card.title, card.subtitle);
        let fill_len = inner.saturating_sub(visible_len(&title_str));
        let top = format!(
            "{}{}{}{}",
            self.rgb(accent_rgb, "╭─", false),
            self.rgb(accent_rgb, &title_str, true),
            self.rgb(accent_rgb, &"─".repeat(fill_len + 1), false),
            self.rgb(accent_rgb, "╮", false),
        );

        let bar_w = if inner >= 36 { 12 } else { 8 };
        let mut body = Vec::new();

        let calls_row = match card.calls_cap {
            Some(cap) if cap > 0 => {
                let pct = ((card.calls_used as f64 / cap as f64) * 100.0).clamp(0.0, 100.0);
                let meter = self.bullet_meter(pct, bar_w);
                format!(
                    "{} {meter} {}/{}",
                    self.muted("Calls "),
                    card.calls_used,
                    cap
                )
            }
            _ => format!(
                "{} {}",
                self.muted("Calls "),
                self.fg(&format!("{} used", card.calls_used))
            ),
        };
        body.push(calls_row);

        let tok_row = match (card.tokens_reported, card.tokens_cap) {
            (Some(used), Some(cap)) if cap > 0 => {
                let pct = ((used as f64 / cap as f64) * 100.0).clamp(0.0, 100.0);
                let meter = self.bullet_meter(pct, bar_w);
                format!("{} {meter} {}/{}", self.muted("Tokens"), used, cap)
            }
            (Some(used), _) => format!(
                "{} {}",
                self.muted("Tokens"),
                self.fg(&format!("{used} reported"))
            ),
            (None, Some(cap)) => format!(
                "{} {}",
                self.muted("Tokens"),
                self.muted(&format!("0 / {cap} (n/r)"))
            ),
            (None, None) => format!("{} {}", self.muted("Tokens"), self.muted("not reported")),
        };
        body.push(tok_row);

        let quota_row = if let Some(ref q) = card.quota {
            if let Some(pct) = q.effective_used_percent() {
                let meter = self.bullet_meter(pct, bar_w);
                format!("{} {meter} {:.0}%", self.muted("Quota "), pct)
            } else if let Some(ref note) = q.note {
                format!(
                    "{} {}",
                    self.muted("Quota "),
                    self.muted(&truncate_chars(note, inner.saturating_sub(7)))
                )
            } else {
                format!("{} {}", self.muted("Quota "), self.muted("unavailable"))
            }
        } else {
            format!(
                "{} {}",
                self.muted("Quota "),
                self.muted(&truncate_chars(&card.quota_hint, inner.saturating_sub(7)))
            )
        };
        body.push(quota_row);

        let foot = if let Some(ref q) = card.quota {
            if let Some(ref reset) = q.reset_at {
                format!(
                    "{} {}",
                    self.muted("Reset "),
                    self.fg(&truncate_chars(reset, inner.saturating_sub(7)))
                )
            } else {
                format!("{} {}", self.muted("Source"), self.muted(&q.source))
            }
        } else {
            format!(
                "{} {}",
                self.muted("Limit "),
                self.muted("local run budget")
            )
        };
        body.push(foot);

        let mut out = vec![top];
        for row in body {
            let padded = pad_visible(&row, inner);
            out.push(format!(
                "{} {} {}",
                self.rgb(accent_rgb, "│", false),
                padded,
                self.rgb(accent_rgb, "│", false)
            ));
        }
        out.push(format!(
            "{}{}{}",
            self.rgb(accent_rgb, "╰", false),
            self.rgb(accent_rgb, &"─".repeat(inner + 2), false),
            self.rgb(accent_rgb, "╯", false)
        ));
        out
    }

    /// Accessible progress meter with semantic color + explicit text status tag.
    pub fn bullet_meter(&self, used_percent: f64, width: usize) -> String {
        let clamped = used_percent.clamp(0.0, 100.0);
        let filled = ((clamped / 100.0) * width as f64).round() as usize;
        let empty = width.saturating_sub(filled);
        let bar_raw = format!("{}{}", "━".repeat(filled), "─".repeat(empty));
        let (rgb, tag) = if clamped >= 85.0 {
            (RGB_RED, "HIGH")
        } else if clamped >= 65.0 {
            (RGB_AMBER, "WARN")
        } else {
            (RGB_AGY, "OK")
        };
        format!(
            "{} {}",
            self.rgb(rgb, &bar_raw, false),
            self.rgb(rgb, tag, true)
        )
    }

    /// Compact horizontal pipeline indicator showing the active stage.
    pub fn pipeline_track(&self, active_stage: &str) {
        let stages = ["plan", "implement", "verify", "review", "commit"];
        let active_idx = stages.iter().position(|s| *s == active_stage).unwrap_or(0);
        let mut parts = Vec::new();
        for (i, name) in stages.iter().enumerate() {
            let label = match *name {
                "plan" => "Plan",
                "implement" => "Code",
                "verify" => "Verify",
                "review" => "Review",
                _ => "Commit",
            };
            if i < active_idx {
                parts.push(self.agy(&format!("● {label}")));
            } else if i == active_idx {
                parts.push(self.codex(&format!("◐ {label}")));
            } else {
                parts.push(self.muted(&format!("○ {label}")));
            }
        }
        let sep = self.border(" ── ");
        println!("\n  {}", parts.join(&sep));
    }

    pub fn milestone_divider(&self, id: &str, title: &str) {
        let label = format!(" {id} · {title} ");
        let rem = self.term_width.saturating_sub(visible_len(&label) + 5);
        println!(
            "\n  {} {}{}",
            self.brand("◆"),
            self.white(&label),
            self.border(&"─".repeat(rem))
        );
    }

    /// Crisp handoff strip showing control moving between Lead, AGY, and Rust.
    pub fn handoff(&self, from: AgentRole, to: AgentRole, message: &str) {
        let from_tag = self.role_tag(from);
        let to_tag = self.role_tag(to);
        let arrow_rgb = self.role_rgb(from);
        let arrow = self.rgb(arrow_rgb, "──▸", true);
        let clean = sanitize_and_truncate(message, 120);
        println!("\n  {from_tag} {arrow} {to_tag}  {}", self.muted(&clean));
    }

    fn role_rgb(&self, role: AgentRole) -> (u8, u8, u8) {
        match role {
            AgentRole::Codex => RGB_CODEX,
            AgentRole::AgyLead => RGB_AGY_LEAD,
            AgentRole::Agy => RGB_AGY,
            AgentRole::Rust => RGB_BRAND,
        }
    }

    fn role_tag(&self, role: AgentRole) -> String {
        match role {
            AgentRole::Codex => self.codex("CODEX"),
            AgentRole::AgyLead => self.agy_lead("AGY-L"),
            AgentRole::Agy => self.agy("AGY"),
            AgentRole::Rust => format!("{}{}", self.white("QT"), self.brand("R")),
        }
    }

    /// Clean, grouped quick-start dock styled in QT LabX white + crimson + zinc.
    /// Wraps cleanly within `self.term_width` on narrow split panes.
    pub fn command_bar(&self) {
        let groups = [
            (
                "Customize",
                &[
                    "/model", "/config", "/engine", "/access", "/skill", "/timeout",
                ][..],
            ),
            (
                "Workflow",
                &["/dev", "/verify", "/discuss", "/plan", "/run"][..],
            ),
            (
                "Inspect",
                &[
                    "/memory", "/doctor", "/limit", "/diff", "/report", "/help", "/quit",
                ][..],
            ),
        ];
        let max_w = self.term_width;
        let label_w = if self.layout_tier() == LayoutTier::Compact {
            9
        } else {
            10
        };
        println!();
        for (label, cmds) in groups {
            let prefix = format!("  {}  ", self.dim(&format!("{label:<label_w$}")));
            let cont_indent = " ".repeat(label_w + 4);
            let mut cur = prefix.clone();
            let mut cur_vis = label_w + 4;
            let mut first = true;
            for c in cmds {
                let styled = if let Some(rest) = c.strip_prefix('/') {
                    format!("{}{}", self.brand("/"), self.white(rest))
                } else {
                    self.white(c)
                };
                let add_len = c.chars().count() + if first { 0 } else { 2 };
                if !first && cur_vis + add_len > max_w {
                    println!("{cur}");
                    cur = format!("{cont_indent}{styled}");
                    cur_vis = label_w + 4 + c.chars().count();
                } else {
                    if !first {
                        cur.push_str("  ");
                        cur_vis += 2;
                    }
                    cur.push_str(&styled);
                    cur_vis += c.chars().count();
                }
                first = false;
            }
            println!("{cur}");
        }
        let tip = if self.layout_tier() == LayoutTier::Compact {
            "Type a goal, or press / for commands (Tab completes)."
        } else {
            "Type your goal directly, or press / for the live command palette (Tab completes, ↑/↓ picks)."
        };
        println!("\n  {}  {}", self.brand("▸"), self.muted(tip));
    }

    /// Formats one in-place live thinking/working spinner line.
    pub fn format_spinner(
        &self,
        role: AgentRole,
        model: &str,
        activity: &str,
        frame_idx: usize,
        elapsed_secs: f64,
    ) -> String {
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let frame = FRAMES[frame_idx % FRAMES.len()];
        let rgb = self.role_rgb(role);
        let who = match role {
            AgentRole::Codex => "CODEX",
            AgentRole::AgyLead => "AGY-L",
            AgentRole::Agy => "AGY  ",
            AgentRole::Rust => "QTR  ",
        };
        format!(
            "  {} {}  {}  {}  {}",
            self.rgb(rgb, frame, true),
            self.rgb(rgb, who, true),
            self.muted(model),
            self.fg(activity),
            self.muted(&format!("{elapsed_secs:.1}s"))
        )
    }

    /// Signature QT LabX prompt: white `qt` + crimson `r` + engine pill + crimson `❯`.
    pub fn prompt_prefix_with_context(
        &self,
        live: bool,
        engine_label: &str,
        skill_label: Option<&str>,
    ) -> String {
        let pill = match skill_label {
            Some(s) => format!("[{engine_label} · {s}]"),
            None => format!("[{engine_label}]"),
        };
        if live {
            format!(
                "{}{}{} {} ",
                self.white("qt"),
                self.brand("r"),
                self.muted(&pill),
                self.brand("❯")
            )
        } else {
            format!(
                "{}{} {} ",
                self.amber("qtr(dry)"),
                self.muted(&pill),
                self.dim("❯")
            )
        }
    }

    /// Displays all scanned AI CLIs on this machine (`✓ READY` vs `○ not installed`).
    pub fn detected_clis_card(&self, clis: &[DetectedCli]) {
        let inner = self.term_width.saturating_sub(4);
        let compact = inner < 64;
        let mut lines = Vec::new();
        for c in clis {
            let (icon, status_txt) = if c.available {
                (
                    self.agy("✓"),
                    self.agy(&format!(
                        "{:<14}",
                        truncate_chars(c.version.as_deref().unwrap_or("ready"), 14)
                    )),
                )
            } else {
                (self.dim("○"), self.dim(&format!("{:<14}", "not installed")))
            };
            let name = if c.available {
                self.white(&format!("{:<12}", c.kind.display_name()))
            } else {
                self.dim(&format!("{:<12}", c.kind.display_name()))
            };
            if compact {
                lines.push(format!("  {icon}  {name} {status_txt}"));
            } else {
                let cap_budget = inner.saturating_sub(34).max(16);
                let caps = self.muted(&truncate_chars(c.kind.capabilities_note(), cap_budget));
                lines.push(format!("  {icon}  {name} {status_txt} {caps}"));
            }
        }
        self.render_box(
            Some("DETECTED AI CLIs · QT LabX"),
            &lines,
            inner,
            RGB_BORDER,
        );
    }

    pub fn engine_selector_card(&self, codex_status: &str, agy_status: &str, codex_ok: bool) {
        let inner = self.term_width.saturating_sub(4);
        let opt1_note = if codex_ok {
            "Recommended when both CLIs are active".to_string()
        } else {
            "unavailable: `codex` CLI not detected in PATH".to_string()
        };
        let lines = vec![
            format!(
                "{}  codex: {}  ·  agy: {}",
                self.dim("Detected CLIs:"),
                if codex_ok {
                    self.codex(codex_status)
                } else {
                    self.amber(codex_status)
                },
                self.agy(agy_status)
            ),
            self.brand_rule(inner),
            self.fg("Choose how qtr should coordinate this repository:"),
            String::new(),
            format!(
                "  {}  {}  {}",
                self.brand("[1]"),
                self.white("Dual Relay      "),
                self.muted("Codex Lead (read-only) + AGY Dev (sandbox)")
            ),
            format!("       {}", self.dim(&opt1_note)),
            format!(
                "  {}  {}  {}",
                self.brand("[2]"),
                self.white("AGY Solo Relay  "),
                self.muted("AGY-Lead (plan/RO) + AGY Dev (sandbox)")
            ),
            format!(
                "       {}",
                self.dim("Full planning, debate & independent review using only AGY")
            ),
            format!(
                "  {}  {}  {}",
                self.brand("[3]"),
                self.white("Saved-Plan Only "),
                self.muted("AGY Dev only; consumes plan JSON, pauses at review")
            ),
        ];
        self.render_box(Some("QTR ENGINE SETUP · QT LabX"), &lines, inner, RGB_BRAND);
    }

    pub fn settings_card(&self, title: &str, rows: &[(String, String, String)], footer: &str) {
        let inner = self.term_width.saturating_sub(4);
        let mut lines = Vec::with_capacity(rows.len() + 2);
        let label_w = rows
            .iter()
            .filter(|(k, _, _)| k != "—")
            .map(|(_, l, _)| l.chars().count())
            .max()
            .unwrap_or(18)
            .clamp(14, (inner / 2).max(16));
        for (key, label, value) in rows {
            if key == "—" {
                lines.push(format!(
                    "  {} {}",
                    self.brand("▸"),
                    self.white(&label.to_uppercase())
                ));
                continue;
            }
            let styled_val = if value == "ON" || value.starts_with("LIVE") {
                self.agy(value)
            } else if value == "OFF" || value == "none" || value == "DRY RUN" {
                self.dim(value)
            } else {
                self.muted(value)
            };
            let key_tag = self.brand(&format!("[{key:>2}]"));
            let lab = self.bold(&format!(
                "{:<width$}",
                truncate_chars(label, label_w),
                width = label_w
            ));
            let val_budget = inner.saturating_sub(label_w + 9).max(16);
            lines.push(format!(
                "  {key_tag}  {lab}  {}",
                if visible_len(&styled_val) > val_budget {
                    self.muted(&truncate_chars(value, val_budget))
                } else {
                    styled_val
                }
            ));
        }
        lines.push(String::new());
        lines.push(self.rgb(RGB_BORDER, &"─".repeat(inner), false));
        for f in wrap_words(footer, inner) {
            lines.push(self.dim(&f));
        }
        self.render_box(Some(title), &lines, inner, RGB_BORDER);
    }

    /// Calm, high-readability 2-line card for local skill search & import lists (zero clipped descriptions).
    pub fn skill_list_card(&self, title: &str, hits: &[LocalSkillSearchHit], footer: &str) {
        let inner = self.term_width.saturating_sub(4);
        let desc_indent = "      ";
        let desc_w = inner.saturating_sub(desc_indent.len()).max(20);
        let mut lines = Vec::new();

        for (i, h) in hits.iter().enumerate() {
            let num = self.brand(&format!("[{:>2}]", i + 1));
            let (status_raw, status_styled) = if h.installed && h.enabled {
                let s = format!("● ON · {}", h.source_label);
                (s.clone(), self.agy(&s))
            } else if h.installed {
                let s = format!("○ OFF · {}", h.source_label);
                (s.clone(), self.dim(&s))
            } else if h.valid {
                let s = format!("↓ import · {}", h.source_label);
                (s.clone(), self.codex(&s))
            } else if h.size_bytes > MAX_SKILL_BYTES as u64 {
                let s = format!("! >12KB · {}", h.source_label);
                (s.clone(), self.amber(&s))
            } else {
                let s = format!("! skip · {}", h.source_label);
                (s.clone(), self.amber(&s))
            };

            let left_plain = format!("  [{:>2}] {}", i + 1, h.id);
            let gap = inner.saturating_sub(visible_len(&left_plain) + visible_len(&status_raw) + 1);
            if gap >= 2 {
                lines.push(format!(
                    "  {num} {}{}{status_styled}",
                    self.bold(&h.id),
                    " ".repeat(gap)
                ));
            } else {
                lines.push(format!("  {num} {}", self.bold(&h.id)));
                lines.push(format!("{desc_indent}{status_styled}"));
            }

            let wrapped = wrap_words(&h.description, desc_w);
            for w in wrapped.into_iter().take(2) {
                lines.push(format!("{desc_indent}{}", self.muted(&w)));
            }
            if i + 1 < hits.len() {
                lines.push(String::new());
            }
        }

        lines.push(self.rgb(RGB_BORDER, &"─".repeat(inner), false));
        for f in wrap_words(footer, inner) {
            lines.push(self.dim(&f));
        }
        self.render_box(Some(title), &lines, inner, RGB_BORDER);
    }

    /// Calm, high-readability 2-line card for online `skills.sh` search results.
    pub fn online_skills_card(&self, title: &str, hits: &[OnlineSkillHit], footer: &str) {
        let inner = self.term_width.saturating_sub(4);
        let sub_indent = "      ";
        let mut lines = Vec::new();

        for (i, h) in hits.iter().enumerate() {
            let num = self.brand(&format!("[{:>2}]", i + 1));
            let inst_raw = h
                .installs
                .map(|n| format!("{} installs", format_install_count(n)))
                .unwrap_or_else(|| "registry".to_string());
            let left_len = 6 + h.name.chars().count();
            let gap = inner.saturating_sub(left_len + inst_raw.chars().count() + 1);
            if gap >= 2 {
                lines.push(format!(
                    "  {num} {}{}{}",
                    self.bold(&h.name),
                    " ".repeat(gap),
                    self.agy(&inst_raw)
                ));
            } else {
                lines.push(format!("  {num} {}", self.bold(&h.name)));
                lines.push(format!("{sub_indent}{}", self.agy(&inst_raw)));
            }
            lines.push(format!(
                "{sub_indent}{}",
                self.dim(&truncate_chars(
                    &h.id,
                    inner.saturating_sub(sub_indent.len())
                ))
            ));
            if i + 1 < hits.len() {
                lines.push(String::new());
            }
        }

        lines.push(self.rgb(RGB_BORDER, &"─".repeat(inner), false));
        for f in wrap_words(footer, inner) {
            lines.push(self.dim(&f));
        }
        self.render_box(Some(title), &lines, inner, RGB_BORDER);
    }

    /// Full per-group AGY account quota breakdown (`5h` & `weekly` limits with remaining bars).
    pub fn quota_buckets_card(&self, buckets: &[QuotaBucket]) {
        if buckets.is_empty() {
            return;
        }
        let inner = self.term_width.saturating_sub(4);
        let mut lines: Vec<String> = Vec::new();
        let mut last_group = String::new();
        let bar_w = if inner >= 78 { 14 } else { 10 };

        for b in buckets {
            if b.group != last_group {
                if !last_group.is_empty() {
                    lines.push(String::new());
                }
                lines.push(format!(
                    "  {} {}",
                    self.brand("▸"),
                    self.white(&b.group.to_uppercase())
                ));
                last_group = b.group.clone();
            }
            let rem = b.remaining_percent.clamp(0.0, 100.0);
            let used = (100.0 - rem).clamp(0.0, 100.0);
            let filled = ((rem / 100.0) * bar_w as f64).round() as usize;
            let bar_raw = format!("{}{}", "━".repeat(filled), "─".repeat(bar_w - filled));
            let bar_rgb = if rem <= 15.0 {
                RGB_RED
            } else if rem <= 35.0 {
                RGB_AMBER
            } else {
                RGB_AGY
            };
            let win_label = match b.window.as_str() {
                "5h" => "5-Hour",
                "weekly" => "Weekly",
                other => other,
            };
            let reset_raw = if rem >= 99.5 {
                "full".to_string()
            } else if let Some(ref note) = b.refresh_note {
                format!("resets {note}")
            } else if let Some(ref ts) = b.reset_at {
                format!("resets {ts}")
            } else {
                String::new()
            };
            let fixed_prefix_w = 4 + 10 + 2 + bar_w + 2 + 8 + 2 + 10 + 2;
            let reset_budget = inner.saturating_sub(fixed_prefix_w);
            let reset_str = if reset_raw.is_empty() || reset_budget < 4 {
                String::new()
            } else if rem >= 99.5 {
                self.dim(&truncate_chars(&reset_raw, reset_budget))
            } else {
                self.muted(&truncate_chars(&reset_raw, reset_budget))
            };
            let row = format!(
                "    {}  {}  {}  {}  {}",
                self.fg(&format!("{win_label:<10}")),
                self.rgb(bar_rgb, &bar_raw, false),
                self.rgb(bar_rgb, &format!("{rem:>3.0}% left"), true),
                self.dim(&format!("({used:>2.0}% used)")),
                reset_str
            );
            lines.push(row);
        }
        self.render_box(Some("AGY ACCOUNT QUOTA · LIVE"), &lines, inner, RGB_AGY);
    }

    /// Clean notice card (used for grouped warnings, timeout recovery, and quick tips).
    pub fn notice_card(&self, title: &str, lines_in: &[String], tone: Tone) {
        let inner = self.term_width.saturating_sub(4);
        let rgb = match tone {
            Tone::Ok => RGB_AGY,
            Tone::Info => RGB_CODEX,
            Tone::Warn => RGB_AMBER,
            Tone::Err => RGB_RED,
        };
        let mut wrapped = Vec::new();
        for l in lines_in {
            for part in wrap_words(l, inner.saturating_sub(2)) {
                wrapped.push(self.fg(&part));
            }
        }
        self.render_box(Some(title), &wrapped, inner, rgb);
    }

    pub fn step_lead(&self, role: AgentRole, stage: &str, model: &str, message: &str) {
        match role {
            AgentRole::AgyLead => {
                let tag = self.agy_lead(&format!("● AGY-L  {stage:<10}"));
                let clean = sanitize_and_truncate(message, 220);
                println!("  {tag} {}  {}", self.muted(model), self.fg(&clean));
            }
            _ => self.step_codex(stage, model, message),
        }
    }

    /// Live progress header rendered above the parallel sub-agent pool tree.
    #[allow(clippy::too_many_arguments)]
    pub fn subagent_pool_header(
        &self,
        done: usize,
        running: usize,
        queued: usize,
        failed: usize,
        total: usize,
        max_parallel: usize,
        elapsed_secs: f64,
    ) -> String {
        let bar_w: usize = 12;
        let filled = if total == 0 {
            0
        } else {
            ((done as f64 / total as f64) * bar_w as f64).round() as usize
        };
        let bar = format!(
            "{}{}",
            self.agy(&"━".repeat(filled)),
            self.border(&"─".repeat(bar_w.saturating_sub(filled)))
        );
        let counts = if done == total {
            let ok = done.saturating_sub(failed);
            if failed == 0 {
                self.agy(&format!("{ok}/{total} done"))
            } else {
                self.amber(&format!("{ok}/{total} done · {failed} failed"))
            }
        } else {
            let mut parts = vec![format!("{done}/{total} done")];
            if running > 0 {
                parts.push(format!("{running} running"));
            }
            if queued > 0 {
                parts.push(format!("{queued} queued"));
            }
            self.fg(&parts.join(" · "))
        };
        format!(
            "  {} {}  {bar}  {}  {}",
            self.agy("◆"),
            counts,
            self.muted(&format!("max {max_parallel} parallel")),
            self.muted(&format!("{elapsed_secs:.1}s"))
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn subagent_tree_row_state(
        &self,
        is_last: bool,
        idx: usize,
        name: &str,
        role: &str,
        state: SubagentVisualState,
        frame_idx: usize,
        elapsed_secs: f64,
        tokens: Option<u64>,
    ) -> String {
        self.subagent_tree_row_with_skill(
            is_last,
            idx,
            name,
            role,
            None,
            state,
            frame_idx,
            elapsed_secs,
            tokens,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn subagent_tree_row_with_skill(
        &self,
        is_last: bool,
        idx: usize,
        name: &str,
        role: &str,
        assigned_skill: Option<&str>,
        state: SubagentVisualState,
        frame_idx: usize,
        elapsed_secs: f64,
        tokens: Option<u64>,
    ) -> String {
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let branch = self.border(if is_last { "└─" } else { "├─" });
        let id = format!("[SA-{idx}]");
        let name_w = if self.layout_tier() == LayoutTier::Compact {
            16
        } else {
            24
        };
        let role_w = if self.layout_tier() == LayoutTier::Compact {
            14
        } else {
            22
        };
        let name_pad = format!("{:<name_w$}", truncate_chars(name, name_w));
        let role_pad = format!("{:<role_w$}", truncate_chars(role, role_w));
        let tok_note = tokens
            .filter(|&t| t > 0)
            .map(|t| format!(" · {t} tok"))
            .unwrap_or_default();
        let skill_badge = assigned_skill
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("  {}", self.codex(&format!("skill:{s}"))))
            .unwrap_or_default();

        match state {
            SubagentVisualState::Queued => format!(
                "  {branch} {} {} {} {} {}{skill_badge}",
                self.muted("◌"),
                self.muted(&id),
                self.muted(&name_pad),
                self.muted(&role_pad),
                self.muted("queued")
            ),
            SubagentVisualState::Running => {
                let spin = self.agy(FRAMES[frame_idx % FRAMES.len()]);
                format!(
                    "  {branch} {spin} {} {} {} {}{skill_badge}",
                    self.agy(&id),
                    self.fg(&name_pad),
                    self.muted(&role_pad),
                    self.muted(&format!("running · {elapsed_secs:.1}s"))
                )
            }
            SubagentVisualState::DoneOk => format!(
                "  {branch} {} {} {} {} {}{skill_badge}",
                self.agy("✓"),
                self.agy(&id),
                self.bold(&name_pad),
                self.muted(&role_pad),
                self.agy(&format!("done · {elapsed_secs:.1}s{tok_note}"))
            ),
            SubagentVisualState::Timeout => format!(
                "  {branch} {} {} {} {} {}{skill_badge}",
                self.amber("⏱"),
                self.amber(&id),
                self.fg(&name_pad),
                self.muted(&role_pad),
                self.amber(&format!("timeout · {elapsed_secs:.1}s"))
            ),
            SubagentVisualState::Failed => format!(
                "  {branch} {} {} {} {} {}{skill_badge}",
                self.red("✕"),
                self.red(&id),
                self.fg(&name_pad),
                self.muted(&role_pad),
                self.red(&format!("failed · {elapsed_secs:.1}s"))
            ),
        }
    }

    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn subagent_tree_row(
        &self,
        is_last: bool,
        idx: usize,
        name: &str,
        role: &str,
        _model: &str,
        done: bool,
        ok: bool,
        frame_idx: usize,
        elapsed_secs: f64,
    ) -> String {
        let state = if !done {
            SubagentVisualState::Running
        } else if ok {
            SubagentVisualState::DoneOk
        } else {
            SubagentVisualState::Failed
        };
        self.subagent_tree_row_state(
            is_last,
            idx,
            name,
            role,
            state,
            frame_idx,
            elapsed_secs,
            None,
        )
    }

    /// Clean single-rail word-wrapped summary for one finished sub-agent.
    pub fn subagent_reply_lines(&self, is_last: bool, sa_idx: usize, name: &str, summary: &str) {
        let outer_rail = self.border(if is_last { " " } else { "│" });
        let accent_rail = self.rgb(RGB_AGY, "│", false);
        let wrap_w = self.term_width.saturating_sub(12).max(36);
        let clean = sanitize_and_truncate(summary, 1800);
        println!(
            "  {outer_rail}  {accent_rail} {}",
            self.muted(&format!("SA-{sa_idx} · {name}"))
        );
        for line in clean.lines() {
            if line.trim().is_empty() {
                continue;
            }
            for w in wrap_words(line, wrap_w) {
                println!("  {outer_rail}  {accent_rail} {}", self.style_inline_md(&w));
            }
        }
    }

    pub fn step_codex(&self, stage: &str, model: &str, message: &str) {
        let tag = self.codex(&format!("● CODEX  {stage:<10}"));
        let clean = sanitize_and_truncate(message, 220);
        println!("  {tag} {}  {}", self.muted(model), self.fg(&clean));
    }

    pub fn step_agy(&self, stage: &str, model: &str, message: &str) {
        let tag = self.agy(&format!("● AGY    {stage:<10}"));
        let clean = sanitize_and_truncate(message, 220);
        println!("  {tag} {}  {}", self.muted(model), self.fg(&clean));
    }

    pub fn step_rust(&self, stage: &str, detail: &str, ok: bool) {
        let qtr_mark = format!("{}{}", self.white("QT"), self.brand("R"));
        let clean = sanitize_and_truncate(detail, 220);
        if ok {
            println!(
                "  {} {qtr_mark}  {}  {}",
                self.agy("✓"),
                self.muted(&format!("{stage:<12}")),
                self.fg(&clean)
            );
        } else {
            println!(
                "  {} {qtr_mark}  {}  {}",
                self.red("✕"),
                self.red(&format!("{stage:<12}")),
                self.fg(&clean)
            );
        }
    }

    pub fn prompt_block(&self, actor: &str, prompt: &str) {
        let rail = self.border("│");
        let wrap_w = self.term_width.saturating_sub(8).max(40);
        println!("\n  {} {}", self.muted("PROMPT →"), self.muted(actor));
        for line in sanitize_and_truncate(prompt, 2048).lines() {
            for w in wrap_words(line, wrap_w) {
                println!("  {rail} {}", self.muted(&w));
            }
        }
    }

    /// Clean word-wrapped reply block with role-accurate color (Codex=cyan, AGY-Lead=violet, AGY=emerald).
    pub fn reply_block(&self, actor: &str, reply: &str, is_codex: bool) {
        let role = if actor.starts_with("AGY-LEAD") || actor.starts_with("AGY-L") {
            AgentRole::AgyLead
        } else if is_codex {
            AgentRole::Codex
        } else {
            AgentRole::Agy
        };
        self.reply_block_role(role, actor, reply);
    }

    pub fn reply_block_role(&self, role: AgentRole, actor: &str, reply: &str) {
        let rgb = self.role_rgb(role);
        let rail = self.rgb(rgb, "│", false);
        let badge = self.rgb(rgb, &format!("◆ {actor}"), true);
        let wrap_w = self.term_width.saturating_sub(6).max(40);
        println!("\n  {badge}");
        for raw_line in sanitize_and_truncate(reply, 16384).lines() {
            let trimmed = raw_line.trim_end();
            if trimmed.is_empty() {
                println!("  {rail}");
                continue;
            }
            if let Some(heading) = trimmed
                .strip_prefix("### ")
                .or_else(|| trimmed.strip_prefix("## "))
                .or_else(|| trimmed.strip_prefix("# "))
            {
                println!("  {rail} {}", self.bold(heading.trim()));
                continue;
            }
            for w in wrap_words(trimmed, wrap_w) {
                println!("  {rail} {}", self.style_inline_md(&w));
            }
        }
    }

    fn style_inline_md(&self, line: &str) -> String {
        if !self.color {
            return line.to_string();
        }
        // Subtle bullet marker replacement (`- ` or `* ` -> colored `• `)
        let (prefix, rest) = if let Some(after) = line.strip_prefix("- ") {
            (format!("{} ", self.muted("•")), after)
        } else if let Some(after) = line.strip_prefix("* ") {
            (format!("{} ", self.muted("•")), after)
        } else {
            (String::new(), line)
        };

        // Lightweight **bold** and `code` highlighting (no raw crash on unmatched markers).
        let mut out = String::with_capacity(rest.len() + 16);
        out.push_str(&prefix);
        let mut s = rest;
        while !s.is_empty() {
            if let Some(rest_bold) = s.strip_prefix("**")
                && let Some(end) = rest_bold.find("**")
            {
                out.push_str(&self.bold(&rest_bold[..end]));
                s = &rest_bold[end + 2..];
            } else if let Some(rest_code) = s.strip_prefix('`')
                && let Some(end) = rest_code.find('`')
            {
                out.push_str(&self.rgb(RGB_CODEX, &rest_code[..end], false));
                s = &rest_code[end + 1..];
            } else {
                let next_special = s
                    .find("**")
                    .into_iter()
                    .chain(s.find('`'))
                    .min()
                    .unwrap_or(s.len());
                if next_special == 0 {
                    let ch = s.chars().next().unwrap();
                    out.push_str(&self.fg(&ch.to_string()));
                    s = &s[ch.len_utf8()..];
                } else {
                    out.push_str(&self.fg(&s[..next_special]));
                    s = &s[next_special..];
                }
            }
        }
        out
    }

    pub fn roadmap_table(
        &self,
        milestones: &[MilestoneConfig],
        completed: &[String],
        active: Option<&str>,
    ) {
        println!("\n  {}", self.bold("ROADMAP"));
        for (idx, m) in milestones.iter().enumerate() {
            let (icon, id_styled) = if completed.contains(&m.id) {
                (self.agy("✓"), self.fg(&m.id))
            } else if active == Some(m.id.as_str()) {
                (self.codex("▸"), self.codex(&m.id))
            } else {
                (self.muted("○"), self.muted(&m.id))
            };
            let hint = if m.subagent_hint.is_some() {
                format!(" {}", self.codex("[subagent]"))
            } else {
                String::new()
            };
            println!(
                "  {icon} {:>2}. {:<18} {}{}",
                idx + 1,
                id_styled,
                self.fg(&m.title),
                hint
            );
            let checks = m
                .checks
                .iter()
                .map(|c| {
                    let cmd = format!("{} {}", c.program, c.args.join(" "))
                        .trim()
                        .to_string();
                    if let Some(ref cwd) = c.cwd {
                        format!("{} ({cmd} in {cwd})", c.name)
                    } else {
                        format!("{} ({cmd})", c.name)
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "       {} {}   {} {}",
                self.muted("paths"),
                self.muted(&m.allowed_paths.join(", ")),
                self.muted("checks"),
                self.muted(&checks)
            );
        }
    }

    pub fn print_config_roadmap(&self, cfg: &Config) {
        self.roadmap_table(&cfg.milestones, &[], None);
    }

    pub fn print_status_card(&self, cp: &Checkpoint, path: &Path) {
        let tone = match cp.status.as_str() {
            "accepted" => Tone::Ok,
            "awaiting_review" | "stopped_for_review" | "dry_run" => Tone::Warn,
            _ => Tone::Err,
        };
        let meta = vec![
            ("Repo", cp.worktree_path.clone()),
            (
                "Branch",
                format!("{} (HEAD {})", cp.branch, short_sha(&cp.starting_head)),
            ),
            (
                "Completed",
                format!(
                    "{} ({})",
                    cp.completed_milestones.len(),
                    if cp.completed_milestones.is_empty() {
                        "none".to_string()
                    } else {
                        cp.completed_milestones.join(", ")
                    }
                ),
            ),
            (
                "Active",
                cp.milestone_id.as_deref().unwrap_or("none").to_string(),
            ),
            (
                "Next (rec)",
                cp.recommended_next_milestone_id
                    .as_deref()
                    .unwrap_or("none")
                    .to_string(),
            ),
            ("Elapsed", format!("{} ms", cp.telemetry.elapsed_ms)),
            ("Checkpoint", path.display().to_string()),
        ];
        self.header(&cp.status.to_uppercase(), tone, &meta);

        let split_present = cp.telemetry.codex_reported_tokens.is_some()
            || cp.telemetry.agy_reported_tokens.is_some();
        let codex_tokens = if split_present {
            cp.telemetry.codex_reported_tokens
        } else {
            cp.telemetry.reported_total_tokens
        };
        let is_agy_solo = cp.engine_mode.as_deref() == Some("agy-solo");
        let left = AgentMeterCard {
            title: if is_agy_solo {
                "AGY-LEAD".to_string()
            } else {
                "CODEX".to_string()
            },
            subtitle: if is_agy_solo {
                "LEAD · PLAN/READ-ONLY".to_string()
            } else {
                "LEAD · READ-ONLY".to_string()
            },
            accent: if is_agy_solo {
                AgentAccent::AgyLead
            } else {
                AgentAccent::Codex
            },
            calls_used: cp.telemetry.codex_plan_calls + cp.telemetry.codex_review_calls,
            calls_cap: None,
            tokens_reported: codex_tokens,
            tokens_cap: None,
            quota: cp.telemetry.codex_quota.clone(),
            quota_hint: if is_agy_solo {
                "shares AGY quota pool".to_string()
            } else {
                "not exposed by CLI".to_string()
            },
        };
        let right = AgentMeterCard {
            title: "AGY".to_string(),
            subtitle: "DEVELOPER · SANDBOX".to_string(),
            accent: AgentAccent::Agy,
            calls_used: cp.telemetry.agy_impl_calls + cp.telemetry.agy_correction_calls,
            calls_cap: None,
            tokens_reported: cp.telemetry.agy_reported_tokens,
            tokens_cap: None,
            quota: cp.telemetry.agy_quota.clone(),
            quota_hint: "run `qtr limits --execute`".to_string(),
        };
        self.limits_panel(&left, &right);

        println!(
            "  {}",
            self.muted("Note: local call counts & reported tokens are NOT provider quota % or billing cost.")
        );

        if !cp.local_commits.is_empty() {
            println!("\n  {}", self.bold("LOCAL COMMITS"));
            for c in &cp.local_commits {
                println!(
                    "  {} {}  {}",
                    self.agy("●"),
                    self.bold(short_sha(&c.sha)),
                    self.muted(&c.milestone_id)
                );
            }
        }
        if let Some(ref reason) = cp.stop_reason {
            println!(
                "\n  {} {}",
                self.red("STOP REASON"),
                self.fg(&sanitize_and_truncate(reason, 360))
            );
        }
    }

    fn render_box(&self, title: Option<&str>, lines: &[String], inner: usize, rgb: (u8, u8, u8)) {
        let title_rgb = if rgb == RGB_BORDER { RGB_WHITE } else { rgb };
        let top = match title {
            Some(raw_t) => {
                let t = truncate_chars(raw_t, inner.saturating_sub(2));
                let pad = inner.saturating_sub(visible_len(&t) + 1);
                format!(
                    "{} {} {}{}",
                    self.rgb(rgb, "╭─", false),
                    self.rgb(title_rgb, &t, true),
                    self.rgb(rgb, &"─".repeat(pad), false),
                    self.rgb(rgb, "╮", false)
                )
            }
            None => format!(
                "{}{}{}",
                self.rgb(rgb, "╭", false),
                self.rgb(rgb, &"─".repeat(inner + 2), false),
                self.rgb(rgb, "╮", false)
            ),
        };
        println!("\n{top}");
        for line in lines {
            println!(
                "{} {} {}",
                self.rgb(rgb, "│", false),
                pad_visible(line, inner),
                self.rgb(rgb, "│", false)
            );
        }
        println!(
            "{}{}{}",
            self.rgb(rgb, "╰", false),
            self.rgb(rgb, &"─".repeat(inner + 2), false),
            self.rgb(rgb, "╯", false)
        );
    }
}

/// Instant RAII startup boot spinner for `qtr` launch (renders immediately on TTY,
/// no-op on non-TTY pipes/tests, erases cleanly on `finish()` or `Drop`).
pub struct StartupSpinner {
    stop: Arc<AtomicBool>,
    stage: Arc<Mutex<String>>,
    handle: Option<JoinHandle<()>>,
    active: bool,
}

impl StartupSpinner {
    pub fn start(ui: Ui, initial_stage: &str) -> Self {
        let is_tty = io::stdout().is_terminal() && io::stdin().is_terminal();
        let stop = Arc::new(AtomicBool::new(false));
        let stage = Arc::new(Mutex::new(initial_stage.to_string()));
        if !is_tty {
            return Self {
                stop,
                stage,
                handle: None,
                active: false,
            };
        }

        let stop_bg = Arc::clone(&stop);
        let stage_bg = Arc::clone(&stage);
        let handle = thread::spawn(move || {
            const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let t0 = Instant::now();
            let mut idx = 0usize;
            while !stop_bg.load(Ordering::Relaxed) {
                let frame = FRAMES[idx % FRAMES.len()];
                let msg = stage_bg
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| "loading…".to_string());
                let elapsed = t0.elapsed().as_secs_f64();
                let max_msg = ui.term_width.saturating_sub(28).max(16);
                let line = format!(
                    "\r\x1b[2K  {} {} {}  {}  {}",
                    ui.brand(frame),
                    ui.brand_wordmark(),
                    ui.white("QTR"),
                    ui.muted(&truncate_chars(&msg, max_msg)),
                    ui.dim(&format!("{elapsed:.1}s"))
                );
                let mut out = io::stdout();
                let _ = out.write_all(line.as_bytes());
                let _ = out.flush();
                idx = idx.wrapping_add(1);
                thread::sleep(Duration::from_millis(80));
            }
        });

        Self {
            stop,
            stage,
            handle: Some(handle),
            active: true,
        }
    }

    pub fn set_stage(&self, next_stage: &str) {
        if let Ok(mut g) = self.stage.lock() {
            *g = next_stage.to_string();
        }
    }

    pub fn finish(mut self) {
        self.clear_internal();
    }

    fn clear_internal(&mut self) {
        if !self.active {
            return;
        }
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let mut out = io::stdout();
        let _ = out.write_all(b"\r\x1b[2K");
        let _ = out.flush();
        self.active = false;
    }
}

impl Drop for StartupSpinner {
    fn drop(&mut self) {
        self.clear_internal();
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Tone {
    Ok,
    Info,
    Warn,
    Err,
}

fn format_install_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub fn short_sha(sha: &str) -> &str {
    if sha.len() > 8 { &sha[..8] } else { sha }
}

/// Soft word-wrapping preserving leading indentation and hard line length limits.
pub fn wrap_words(line: &str, max_width: usize) -> Vec<String> {
    let width = max_width.max(16);
    if line.chars().count() <= width {
        return vec![line.to_string()];
    }
    let indent_len = line
        .chars()
        .take_while(|c| *c == ' ')
        .count()
        .min(width / 3);
    let indent = " ".repeat(indent_len);
    let mut out = Vec::new();
    let mut current = indent.clone();
    let mut cur_len = indent_len;

    for word in line.split_whitespace() {
        let wlen = word.chars().count();
        if cur_len == indent_len {
            if indent_len + wlen <= width {
                current.push_str(word);
                cur_len += wlen;
            } else {
                // Hard-break an extra-long single token cleanly on char boundaries.
                let chars: Vec<char> = word.chars().collect();
                let mut pos = 0;
                while pos < chars.len() {
                    let take = (width - indent_len).max(1);
                    let chunk: String = chars[pos..(pos + take).min(chars.len())].iter().collect();
                    out.push(format!("{indent}{chunk}"));
                    pos += take;
                }
            }
        } else if cur_len + 1 + wlen <= width {
            current.push(' ');
            current.push_str(word);
            cur_len += 1 + wlen;
        } else {
            out.push(current);
            current = format!("{indent}{word}");
            cur_len = indent_len + wlen;
        }
    }
    if cur_len > indent_len || out.is_empty() {
        out.push(current);
    }
    out
}

/// Counts visible terminal columns by skipping ANSI CSI escape sequences (`\x1b[...m`).
pub fn visible_len(s: &str) -> usize {
    let mut len = 0usize;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if let Some(next) = chars.next()
                && next == '['
            {
                for esc in chars.by_ref() {
                    if ('@'..='~').contains(&esc) {
                        break;
                    }
                }
            }
            continue;
        }
        len += 1;
    }
    len
}

fn pad_visible(s: &str, target: usize) -> String {
    let vlen = visible_len(s);
    if vlen == target {
        return s.to_string();
    }
    if vlen < target {
        return format!("{s}{}", " ".repeat(target - vlen));
    }
    truncate_visible_ansi(s, target)
}

/// Truncates a string that may contain ANSI CSI escapes to exact `target` visible columns,
/// appending `…` and resetting ANSI style cleanly so box borders never drift on narrow panes.
fn truncate_visible_ansi(s: &str, target: usize) -> String {
    if target == 0 {
        return String::new();
    }
    let keep = target.saturating_sub(1);
    let mut out = String::with_capacity(s.len());
    let mut seen_ansi = false;
    let mut vis = 0usize;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            seen_ansi = true;
            out.push(c);
            if let Some(next) = chars.next() {
                out.push(next);
                if next == '[' {
                    for esc in chars.by_ref() {
                        out.push(esc);
                        if ('@'..='~').contains(&esc) {
                            break;
                        }
                    }
                }
            }
            continue;
        }
        if vis >= keep {
            break;
        }
        out.push(c);
        vis += 1;
    }
    out.push('…');
    if seen_ansi {
        out.push_str("\x1b[0m");
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_len_ignores_truecolor_ansi_sequences() {
        let styled = "\x1b[1;38;2;34;197;94mQTR\x1b[0m  \x1b[38;2;148;163;184mOK\x1b[0m";
        assert_eq!(visible_len(styled), 7);
    }

    #[test]
    fn bullet_meter_includes_text_label_for_accessibility() {
        let ui = Ui {
            color: false,
            term_width: 90,
        };
        assert!(ui.bullet_meter(20.0, 10).contains("OK"));
        assert!(ui.bullet_meter(72.0, 10).contains("WARN"));
        assert!(ui.bullet_meter(92.0, 10).contains("HIGH"));
    }

    #[test]
    fn wrap_words_respects_max_width_and_preserves_breaks() {
        let long = "Audit every single backend module carefully including auth, RLS, billing, and negative tests.";
        let wrapped = wrap_words(long, 32);
        assert!(wrapped.len() >= 3);
        for line in &wrapped {
            assert!(line.chars().count() <= 32, "line exceeded 32: {line}");
        }
    }

    #[test]
    fn logo_rows_have_uniform_column_widths() {
        for row in LOGO_QT_LAB {
            assert_eq!(
                row.chars().count(),
                38,
                "QT Lab row width mismatch: '{row}'"
            );
        }
        for row in LOGO_X_CIRCUIT {
            assert_eq!(
                row.chars().count(),
                11,
                "X circuit row width mismatch: '{row}'"
            );
        }
    }

    #[test]
    fn responsive_width_clamps_min_and_max_with_three_tiers() {
        assert_eq!(clamp_term_width(30), MIN_UI_WIDTH);
        assert_eq!(clamp_term_width(64), 64);
        assert_eq!(clamp_term_width(92), 92);
        assert_eq!(clamp_term_width(220), MAX_UI_WIDTH);

        let compact = Ui {
            color: false,
            term_width: clamp_term_width(58),
        };
        let standard = Ui {
            color: false,
            term_width: clamp_term_width(94),
        };
        let wide = Ui {
            color: false,
            term_width: clamp_term_width(200),
        };
        assert_eq!(compact.layout_tier(), LayoutTier::Compact);
        assert_eq!(standard.layout_tier(), LayoutTier::Standard);
        assert_eq!(wide.layout_tier(), LayoutTier::Wide);
        assert_eq!(wide.term_width, MAX_UI_WIDTH);
    }

    #[test]
    fn pad_visible_truncates_long_ansi_strings_cleanly_to_exact_column_width() {
        let styled = "\x1b[1;38;2;239;35;41mQT LabX Relay Very Long Unbounded Text Line\x1b[0m";
        let truncated = pad_visible(styled, 16);
        assert_eq!(visible_len(&truncated), 16);
        assert!(truncated.contains('…'));
        assert!(truncated.ends_with("\x1b[0m"));
    }
}
