//! Pure wardrobe rules. Rendering metadata and unlock rules share one catalog.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, Deserialize)]
pub struct Item {
    pub id: String,
    pub slot: String,
    pub set: Option<String>,
    pub source: String,
    pub weight: u32,
    pub cost: u32,
    pub metric: Option<String>,
    pub target: Option<u64>,
    #[serde(default)]
    pub bonus_fragments: u32,
}
pub fn catalog() -> &'static [Item] {
    static ITEMS: OnceLock<Vec<Item>> = OnceLock::new();
    ITEMS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../src/features/pet/catalog.json"))
            .expect("embedded pet catalog must be valid")
    })
}
pub type Outfit = BTreeMap<String, String>;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Wardrobe {
    pub owned: Vec<String>,
    pub equipped: Outfit,
    pub presets: Vec<Outfit>,
    pub seconds: u64,
    #[serde(default)]
    pub inputs: u64,
    pub days: u32,
    pub last_day: String,
    pub daily_rolls: u32,
    pub roll_seconds: u64,
    pub misses: u32,
    pub fragments: u32,
    pub tone: String,
}
impl Wardrobe {
    /// Backfill catalog gifts in existing saves without granting duplicate fragments.
    pub fn ensure_starters(&mut self) -> bool {
        let before = self.owned.len();
        for item in catalog().iter().filter(|item| item.source == "starter") {
            if !self.owned.contains(&item.id) {
                self.owned.push(item.id.clone());
            }
        }
        self.owned.len() != before
    }

    pub fn from_legacy(skin: &str, unlocked: &[String]) -> Self {
        let mut wardrobe = Self {
            owned: Vec::new(),
            equipped: Outfit::new(),
            presets: vec![Outfit::new(); 3],
            seconds: 0,
            inputs: 0,
            days: 0,
            last_day: String::new(),
            daily_rolls: 0,
            roll_seconds: 0,
            misses: 0,
            fragments: 0,
            tone: "mixed".into(),
        };
        wardrobe.ensure_starters();
        if skin == "mage" || unlocked.iter().any(|s| s == "mage") {
            wardrobe.owned.push("circlet".into());
            if skin == "mage" {
                wardrobe.equipped.insert("head".into(), "circlet".into());
            }
        }
        wardrobe
    }
    fn grant(&mut self, id: &str, achievement: bool) -> Reward {
        let duplicate = self.owned.iter().any(|owned| owned == id);
        if duplicate {
            self.fragments = self.fragments.saturating_add(4);
        } else {
            self.owned.push(id.into());
        }
        let bonus_fragments = if achievement && !duplicate {
            catalog()
                .iter()
                .find(|item| item.id == id)
                .map_or(0, |item| item.bonus_fragments)
        } else {
            0
        };
        self.fragments = self.fragments.saturating_add(bonus_fragments);
        Reward {
            id: id.into(),
            duplicate,
            achievement,
            bonus_fragments,
        }
    }
    pub fn advance_activity(
        &mut self,
        seconds: u64,
        inputs: u64,
        day: &str,
        random: impl FnMut(u32) -> u32,
    ) -> Vec<Reward> {
        self.inputs = self.inputs.saturating_add(inputs);
        if inputs > 0 && seconds == 0 && day > self.last_day.as_str() {
            self.last_day = day.into();
            self.days = self.days.saturating_add(1);
            self.daily_rolls = 0;
        }
        self.advance(seconds, day, random)
    }
    /// Randomness and civil time are provided by the runtime, never the webview.
    pub fn advance(
        &mut self,
        seconds: u64,
        day: &str,
        mut random: impl FnMut(u32) -> u32,
    ) -> Vec<Reward> {
        let mut rewards = Vec::new();
        if seconds == 0 {
            return self.unlock_achievements();
        }
        if day > self.last_day.as_str() {
            self.last_day = day.into();
            self.days = self.days.saturating_add(1);
            self.daily_rolls = 0;
        }
        self.seconds = self.seconds.saturating_add(seconds);
        // Only credit time that can be used before today's last opportunity.
        // Any time after the twelfth roll belongs solely to achievements.
        let remaining = u64::from(12_u32.saturating_sub(self.daily_rolls)) * 600;
        if remaining > 0 {
            self.roll_seconds = self.roll_seconds.saturating_add(seconds).min(remaining);
        }
        while self.roll_seconds >= 600 && self.daily_rolls < 12 {
            self.roll_seconds -= 600;
            self.daily_rolls += 1;
            if self.misses >= 15 || random(100) < 10 {
                self.misses = 0;
                let total = catalog().iter().map(|i| i.weight).sum();
                let mut choice = random(total);
                for item in catalog().iter().filter(|i| i.weight > 0) {
                    if choice < item.weight {
                        rewards.push(self.grant(&item.id, false));
                        break;
                    }
                    choice -= item.weight;
                }
            } else {
                self.misses += 1;
                // Even a miss advances targeted redemption; no endless duplicate grind.
                self.fragments = self.fragments.saturating_add(1);
            }
        }
        if self.daily_rolls >= 12 {
            self.roll_seconds = 0;
        }
        rewards.extend(self.unlock_achievements());
        rewards
    }
    pub fn unlock_achievements(&mut self) -> Vec<Reward> {
        let mut rewards = Vec::new();
        // A newly unlocked item can finish a collection milestone in the same transaction.
        loop {
            let before = rewards.len();
            for item in catalog().iter().filter(|i| i.source == "achievement") {
                let progress = match item.metric.as_deref() {
                    Some("days") => self.days as u64,
                    Some("seconds") => self.seconds,
                    Some("inputs") => self.inputs,
                    Some("owned") => catalog()
                        .iter()
                        .filter(|entry| self.owned.contains(&entry.id))
                        .count() as u64,
                    _ => continue,
                };
                if progress >= item.target.unwrap_or(u64::MAX) && !self.owned.contains(&item.id) {
                    rewards.push(self.grant(&item.id, true));
                }
            }
            if rewards.len() == before {
                break;
            }
        }
        rewards
    }
    pub fn apply(&mut self, action: Action) -> Result<(), String> {
        match action {
            Action::Equip { id } => {
                let item = catalog().iter().find(|i| i.id == id).ok_or("装扮不存在")?;
                if !self.owned.contains(&id) {
                    return Err("尚未拥有该装扮".into());
                }
                self.equipped.insert(item.slot.clone(), id);
            }
            Action::EquipSet { set } => {
                // Resolve the entire set from the shared catalog before changing any slot.
                let mut outfit = Outfit::new();
                for item in catalog().iter().filter(|i| i.set.as_ref() == Some(&set)) {
                    if !self.owned.contains(&item.id) {
                        return Err("尚未集齐该套装".into());
                    }
                    outfit.insert(item.slot.clone(), item.id.clone());
                }
                if outfit.is_empty() {
                    return Err("套装不存在".into());
                }
                self.equipped.extend(outfit);
            }
            Action::Unequip { slot } => {
                self.equipped.remove(&slot);
            }
            Action::Clear => self.equipped.clear(),
            Action::Redeem { id } => {
                let item = catalog().iter().find(|i| i.id == id).ok_or("装扮不存在")?;
                if item.source != "random" || self.owned.contains(&id) {
                    return Err("该装扮不可兑换".into());
                }
                if self.fragments < item.cost {
                    return Err("装扮碎片不足".into());
                }
                self.fragments -= item.cost;
                self.owned.push(id);
            }
            Action::Tone { tone } => {
                if !["mixed", "gentle", "snarky"].contains(&tone.as_str()) {
                    return Err("未知语气".into());
                }
                self.tone = tone;
            }
            Action::SavePreset { index } => {
                if index >= 3 {
                    return Err("搭配栏不存在".into());
                }
                self.presets.resize_with(3, Outfit::new);
                self.presets[index] = self.equipped.clone();
            }
            Action::LoadPreset { index } => {
                self.equipped = self.presets.get(index).ok_or("搭配栏不存在")?.clone();
            }
        }
        Ok(())
    }
}
#[derive(Clone, Serialize)]
pub struct Reward {
    pub id: String,
    pub duplicate: bool,
    pub achievement: bool,
    pub bonus_fragments: u32,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    Equip { id: String },
    EquipSet { set: String },
    Unequip { slot: String },
    Clear,
    Redeem { id: String },
    Tone { tone: String },
    SavePreset { index: usize },
    LoadPreset { index: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holiday_gifts_reach_existing_wardrobes_once_and_preserve_outfits() {
        let mut w = Wardrobe::from_legacy("mage", &[]);
        w.owned = vec!["cloth-cap", "red-scarf", "bell", "circlet"]
            .into_iter()
            .map(String::from)
            .collect();
        w.fragments = 7;
        w.apply(Action::SavePreset { index: 0 }).unwrap();
        let original = w.equipped.clone();
        assert!(w.ensure_starters());
        let mut fresh = Wardrobe::from_legacy("mage", &[]);
        fresh.owned.sort();
        w.owned.sort();
        assert_eq!(w.owned, fresh.owned);
        assert_eq!(w.equipped, original);
        let mut restored: Wardrobe =
            serde_json::from_value(serde_json::to_value(&w).unwrap()).unwrap();
        assert!(!restored.ensure_starters());
        assert_eq!(restored.fragments, 7);
        assert_eq!(restored.presets[0], original);
    }

    #[test]
    fn holiday_sets_apply_atomically_and_keep_unrelated_slots_and_presets() {
        let mut w = Wardrobe::from_legacy("mage", &[]);
        w.fragments = 12;
        w.apply(Action::Redeem {
            id: "glasses".into(),
        })
        .unwrap();
        w.apply(Action::Equip {
            id: "glasses".into(),
        })
        .unwrap();
        w.apply(Action::SavePreset { index: 0 }).unwrap();
        for set in ["christmas", "new-year"] {
            let action =
                serde_json::from_value(serde_json::json!({"kind":"equip_set","set":set})).unwrap();
            w.apply(action).unwrap();
            assert_eq!(w.equipped.len(), 5);
            assert_eq!(w.equipped["face"], "glasses");
            for item in catalog().iter().filter(|i| i.set.as_deref() == Some(set)) {
                assert_eq!(w.equipped[&item.slot], item.id);
                assert_eq!((item.weight, item.cost), (0, 0));
            }
        }
        let before = w.equipped.clone();
        w.owned.retain(|id| id != "ribbon-gift");
        for set in ["unknown", "christmas"] {
            assert!(w.apply(Action::EquipSet { set: set.into() }).is_err());
            assert_eq!(w.equipped, before);
        }
        w.apply(Action::LoadPreset { index: 0 }).unwrap();
        assert_eq!(w.equipped["head"], "circlet");
        assert_eq!(w.equipped.len(), 2);
    }

    #[test]
    fn old_saves_default_to_zero_inputs_without_losing_progress() {
        let mut old = Wardrobe::from_legacy("mage", &[]);
        old.seconds = 12345;
        let mut json = serde_json::to_value(&old).unwrap();
        json.as_object_mut().unwrap().remove("inputs");
        let restored: Wardrobe = serde_json::from_value(json).unwrap();
        assert_eq!(restored.inputs, 0);
        assert_eq!(restored.seconds, 12345);
        assert!(restored.owned.contains(&"circlet".to_string()));
    }

    #[test]
    fn input_only_batches_unlock_once_and_survive_reload() {
        let mut w = Wardrobe::from_legacy("default", &[]);
        let rewards = w.advance_activity(0, 10000, "2026-09-25", |_| 99);
        assert_eq!(w.inputs, 10000);
        assert_eq!(w.seconds, 0);
        assert_eq!(w.days, 1);
        assert_eq!(
            rewards
                .iter()
                .find(|r| r.id == "rhythm-wraps")
                .unwrap()
                .bonus_fragments,
            12
        );
        assert_eq!(w.fragments, 12);
        let mut restored: Wardrobe =
            serde_json::from_str(&serde_json::to_string(&w).unwrap()).unwrap();
        assert!(restored
            .advance_activity(0, 1, "2026-09-25", |_| 99)
            .is_empty());
        assert_eq!(restored.fragments, 12);
        assert_eq!(restored.days, 1);
        restored.advance_activity(0, 1, "2026-09-27", |_| 99);
        assert_eq!(restored.days, 2);
    }

    #[test]
    fn collection_rewards_follow_redemption_and_do_not_repeat() {
        let mut w = Wardrobe::from_legacy("default", &[]);
        w.owned = catalog()
            .iter()
            .filter(|i| i.source != "achievement")
            .take(19)
            .map(|i| i.id.clone())
            .collect();
        let id = catalog()
            .iter()
            .find(|i| i.source == "random" && !w.owned.contains(&i.id))
            .unwrap()
            .id
            .clone();
        w.fragments = 100;
        w.apply(Action::Redeem { id }).unwrap();
        let before = w.fragments;
        let rewards = w.unlock_achievements();
        assert!(rewards.iter().any(|r| r.id == "sun-crown"));
        assert_eq!(w.fragments, before + 12);
        assert!(w.unlock_achievements().is_empty());
        assert_eq!(w.fragments, before + 12);
    }

    #[test]
    fn daily_cap_does_not_cap_stats_or_achievement_rewards() {
        let mut w = Wardrobe::from_legacy("default", &[]);
        w.last_day = "2026-09-25".into();
        w.daily_rolls = 12;
        w.seconds = 359999;
        let rewards = w.advance_activity(1, 100000, "2026-09-25", |_| {
            panic!("No random rolls past cap")
        });
        assert_eq!(w.seconds, 360000);
        assert_eq!(w.inputs, 100000);
        assert_eq!(w.daily_rolls, 12);
        assert_eq!(w.roll_seconds, 0);
        assert!(rewards.iter().any(|r| r.id == "heart-locket"));
        assert!(rewards.iter().any(|r| r.id == "music-sprite"));
    }

    #[test]
    fn wings_and_auras_coexist_with_capes_and_survive_presets_and_reload() {
        let mut w = Wardrobe::from_legacy("mage", &[]);
        w.fragments = 100;
        for id in ["feather-wings", "moon-aura", "paladin-cape"] {
            w.apply(Action::Redeem { id: id.into() }).unwrap();
            w.apply(Action::Equip { id: id.into() }).unwrap();
        }
        w.apply(Action::SavePreset { index: 0 }).unwrap();
        let mut restored: Wardrobe =
            serde_json::from_str(&serde_json::to_string(&w).unwrap()).unwrap();
        assert_eq!(restored.equipped.get("head").unwrap(), "circlet");
        assert_eq!(restored.equipped.get("body").unwrap(), "paladin-cape");
        assert_eq!(restored.equipped.get("wings").unwrap(), "feather-wings");
        assert_eq!(restored.equipped.get("aura").unwrap(), "moon-aura");
        for slot in ["wings", "aura"] {
            restored
                .apply(Action::Unequip { slot: slot.into() })
                .unwrap();
        }
        assert_eq!(restored.equipped.len(), 2);
        restored.apply(Action::LoadPreset { index: 0 }).unwrap();
        assert_eq!(restored.equipped, w.equipped);
        assert_eq!(restored.fragments, 52);
    }

    #[test]
    fn new_random_accessories_are_in_the_weighted_pool_and_duplicates_grant_fragments() {
        for id in ["feather-wings", "moon-aura", "mushroom-cap", "spark-cuffs"] {
            let offset: u32 = catalog()
                .iter()
                .take_while(|item| item.id != id)
                .map(|item| item.weight)
                .sum();
            let mut w = Wardrobe::from_legacy("default", &[]);
            for duplicate in [false, true] {
                let mut choices = [0, offset].into_iter();
                let rewards = w.advance(600, "2026-10-08", |_| choices.next().unwrap());
                assert_eq!(rewards.len(), 1);
                assert_eq!(rewards[0].id, id);
                assert_eq!(rewards[0].duplicate, duplicate);
            }
            assert_eq!(w.fragments, 4);
        }
    }

    #[test]
    fn new_wing_and_aura_milestones_use_existing_progress_and_only_grant_once() {
        let mut w = Wardrobe::from_legacy("default", &[]);
        w.seconds = 720000;
        w.days = 60;
        let rewards = w.unlock_achievements();
        for id in ["constellation-wings", "rainbow-aura"] {
            let reward = rewards.iter().find(|reward| reward.id == id).unwrap();
            assert!(reward.achievement);
            assert_eq!(reward.bonus_fragments, 24);
        }
        let before = w.fragments;
        let mut restored: Wardrobe =
            serde_json::from_str(&serde_json::to_string(&w).unwrap()).unwrap();
        assert!(restored.unlock_achievements().is_empty());
        assert_eq!(restored.fragments, before);
        assert!(restored
            .apply(Action::Redeem {
                id: "rainbow-aura".into()
            })
            .is_err());
    }
}
