//! Adapted from wechat-core's MIT-licensed official_account_types.rs.
//! Copyright (c) 2026 Nick Yu and contributors.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;

pub const TARGET_BUTTON: &str = "玩家二维码";
const MAX_MENU_ITEMS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Group,
    Click,
    View,
    MiniProgram,
    Other,
}

#[derive(Serialize)]
pub struct Button {
    slot: u32,
    name: String,
    kind: Kind,
    #[serde(skip)]
    id: Option<String>,
    #[serde(skip)]
    key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    children: Vec<Button>,
}

#[derive(Serialize)]
pub struct Menu {
    generation: u32,
    account: String,
    pub buttons: Vec<Button>,
}

pub struct Click {
    pub account: String,
    pub id: u32,
    pub key: String,
}

pub fn validate_id(value: &str) -> Result<()> {
    let tail = value.strip_prefix("gh_").context("official_account_id")?;
    ensure!(
        !tail.is_empty()
            && value.len() <= 128
            && tail.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "official_account_id"
    );
    Ok(())
}

impl Menu {
    /// The attributes API gives us the value of MMBizMenu directly.
    pub fn parse(account: String, generation: u32, raw: &str) -> Result<Self> {
        validate_id(&account)?;
        ensure!(raw.len() <= 512 * 1024, "menu_invalid");
        let mut value: Value = serde_json::from_str(raw)?;
        if let Value::String(inner) = value {
            value = serde_json::from_str(&inner)?;
        }
        let items = value["button_list"].as_array().context("menu_invalid")?;
        let mut total = 0;
        let buttons = items
            .iter()
            .filter_map(|value| parse_button(value, &mut total, true))
            .collect();
        Ok(Self {
            generation,
            account,
            buttons,
        })
    }

    pub fn authorize(&self, generation: u32, slot: u32, image_expected: bool) -> Result<Click> {
        ensure!(
            image_expected && generation == self.generation,
            "menu_unconfirmed"
        );
        let button = self
            .buttons
            .iter()
            .flat_map(|parent| std::iter::once(parent).chain(parent.children.iter()))
            .find(|button| button.slot == slot)
            .context("menu_button_unknown")?;
        ensure!(
            button.kind == Kind::Click
                && button.name == TARGET_BUTTON
                && button.children.is_empty(),
            "menu_button_unsupported"
        );
        let id = button
            .id
            .as_ref()
            .and_then(|value| value.parse().ok())
            .context("menu_button_invalid")?;
        let key = button
            .key
            .as_ref()
            .filter(|key| !key.is_empty() && !key.chars().any(char::is_control))
            .context("menu_button_invalid")?;
        Ok(Click {
            account: self.account.clone(),
            id,
            key: key.clone(),
        })
    }
}

fn clean_text(raw: &str, max: usize) -> Option<String> {
    let raw = raw.trim();
    (!raw.is_empty() && raw.len() <= max && !raw.contains('\0')).then(|| {
        raw.chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect()
    })
}

fn parse_button(value: &Value, total: &mut usize, parent: bool) -> Option<Button> {
    if *total >= MAX_MENU_ITEMS {
        return None;
    }
    let obj = value.as_object()?;
    let name = clean_text(obj.get("name")?.as_str()?, 256)?;
    let slot = *total as u32;
    *total += 1;
    let kind = match obj.get("type").and_then(Value::as_i64).unwrap_or(0) {
        0 => Kind::Group,
        1 => Kind::Click,
        2 => Kind::View,
        5 => Kind::MiniProgram,
        _ => Kind::Other,
    };
    let id = obj.get("id").and_then(|v| match v {
        Value::String(s) => clean_text(s, 128),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });
    let key = if kind == Kind::Click {
        obj.get("key")
            .and_then(Value::as_str)
            .and_then(|s| clean_text(s, 512))
    } else {
        None
    };
    let url = if kind == Kind::View {
        obj.get("value")
            .or_else(|| obj.get("url"))
            .and_then(Value::as_str)
            .and_then(|s| clean_text(s, 4096))
            .filter(|s| wechat_protocol::media::validate_shared_link_url(s).is_ok())
    } else {
        None
    };
    let children = if parent {
        obj.get("sub_button_list")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|child| parse_button(child, total, false))
            .collect()
    } else {
        Vec::new()
    };
    Some(Button {
        slot,
        name,
        kind,
        id,
        key,
        url,
        children,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_current_confirmed_target_click_can_submit() {
        let raw = r#"{"button_list":[{"name":"导航","type":0,"sub_button_list":[{"name":"玩家二维码","type":1,"id":"17","key":"synthetic"}]},{"name":"玩家二维码","type":2,"id":17,"key":"synthetic"},{"name":"玩家二维码","type":5,"id":17},{"name":"其它","type":1,"id":18,"key":"other"}]}"#;
        let menu = Menu::parse("gh_fixture".into(), 2, raw).unwrap();
        assert_eq!(menu.authorize(2, 1, true).unwrap().id, 17);
        for (generation, slot, confirmed) in [
            (1, 1, true),
            (2, 1, false),
            (2, 2, true),
            (2, 3, true),
            (2, 4, true),
        ] {
            assert!(menu.authorize(generation, slot, confirmed).is_err());
        }
        assert!(!serde_json::to_string(&menu).unwrap().contains("synthetic"));
    }
}
