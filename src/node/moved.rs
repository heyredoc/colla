//! colla 原本叫 crew。用過的人第一次執行 colla 時，把設定、紀錄和 skill 搬到新名字底下。

use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::config::{Paths, Taste};
use crate::sys;

const OLD: &str = "crew";
const NEW: &str = "colla";

/// `colla skill --install` 會放說明的地方
const SKILLS: [&str; 2] = [".agents/skills", ".claude/skills"];

fn old_state(paths: &Paths) -> PathBuf {
    paths.home.join(".local/state").join(OLD)
}

/// 還在背景執行的 crew。
pub fn old_node(paths: &Paths) -> Option<UnixStream> {
    UnixStream::connect(old_state(paths).join("node.sock")).ok()
}

/// 要先等 crew 結束，才能把紀錄搬過來。
pub fn blocked(paths: &Paths) -> bool {
    at_home(paths) && !paths.state.exists() && old_node(paths).is_some()
}

/// 等 crew 收拾完。
pub fn wait(paths: &Paths) {
    let end = Instant::now() + Duration::from_secs(5);
    while old_node(paths).is_some() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 示範與測試用的是別的資料夾，不要動到使用者的東西。
fn at_home(paths: &Paths) -> bool {
    paths.state == paths.home.join(".local/state").join(NEW)
}

/// 有東西才搬，搬過就不會再搬。回傳這次有沒有搬。
pub fn settle(paths: &Paths) -> bool {
    if !at_home(paths) {
        return false;
    }
    let from = paths.home.join(".config").join(OLD);
    let to = paths.home.join(".config").join(NEW);
    if from.is_dir() && !to.exists() && fs::rename(&from, &to).is_ok() {
        // 這兩個是跟著名字走的預設值
        if let Ok(s) = fs::read_to_string(&paths.config) {
            let new = s.replace("/run/crew/", "/run/colla/").replace("localhost/crew-box", "localhost/colla-box");
            if new != s {
                let _ = fs::write(&paths.config, new);
            }
        }
    }
    let from = old_state(paths);
    let there = from.symlink_metadata().is_ok_and(|m| m.is_dir());
    if !there || paths.state.exists() || old_node(paths).is_some() || fs::rename(&from, &paths.state).is_err() {
        return false;
    }
    if paths.state.join("trees").is_dir() {
        // 獨立副本有時候放在這裡，git 記得的是原本的位置
        let _ = symlink(NEW, &from);
    }
    forget_check(paths);
    Taste { renamed: true, ..Taste::load(paths) }.save(paths);
    true
}

/// 沙箱映像的名稱和裡面的路徑都換了，要替同事執行的人得重新測一次。
fn forget_check(paths: &Paths) {
    let _ = fs::remove_dir_all(paths.state.join("agent"));
    let file = paths.state.join("state.json");
    let Some(mut all) = fs::read(&file).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else {
        return;
    };
    if all.as_object_mut().is_some_and(|o| o.remove("checked").is_some()) {
        let _ = sys::write_atomic(&file, &serde_json::to_vec(&all).unwrap_or_default());
    }
}

/// 刪掉教 agent 使用 crew 的說明。回傳原本有沒有。
pub fn drop_skill(paths: &Paths) -> bool {
    let mut had = false;
    for at in SKILLS.map(|s| paths.home.join(s).join(OLD)) {
        let file = at.join("SKILL.md");
        // 只刪這個工具自己放的
        if fs::read_to_string(&file).is_ok_and(|s| s.starts_with("---\nname: crew\n")) {
            had |= fs::remove_file(&file).is_ok();
            let _ = fs::remove_dir(&at);
        }
    }
    had
}

/// Claude Code 的設定裡還留著舊的指令。那是使用者自己合併進去的，所以只提醒，不代為修改。
pub fn old_hooks(paths: &Paths) -> bool {
    fs::read_to_string(paths.home.join(".claude/settings.json")).is_ok_and(|s| s.contains("crew signal"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Home(Paths);

    impl Home {
        fn new() -> Self {
            let home = std::env::temp_dir().join(format!("colla-moved-{}", sys::hex(&sys::random::<6>())));
            fs::create_dir_all(&home).unwrap();
            let (state, config) = (home.join(".local/state/colla"), home.join(".config/colla/config.toml"));
            Self(Paths { home, state, config })
        }

        fn put(&self, at: &str, text: &str) -> &Self {
            let p = self.0.home.join(at);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
            self
        }

        fn get(&self, at: &str) -> String {
            fs::read_to_string(self.0.home.join(at)).unwrap_or_default()
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0.home);
        }
    }

    #[test]
    fn everything_moves_once() {
        let h = Home::new();
        assert!(!settle(&h.0), "沒用過 crew 的人什麼都不會發生");
        h.put(".config/crew/config.toml", "image = \"localhost/crew-box:1\"\nhub = \"/run/crew/hub.sock\"\n");
        h.put(".local/state/crew/state.json", r#"{"last":7,"checked":{"passed":true}}"#);
        h.put(".local/state/crew/taste.json", r#"{"lang":"en","theme":"green"}"#);
        h.put(".local/state/crew/agent/.crew", "x").put(".local/state/crew/trees/a/f", "副本");
        assert!(settle(&h.0));
        assert_eq!(
            h.get(".config/colla/config.toml"),
            "image = \"localhost/colla-box:1\"\nhub = \"/run/colla/hub.sock\"\n"
        );
        assert_eq!(h.get(".local/state/colla/state.json"), r#"{"last":7}"#, "隔離測試要重新做");
        assert!(!h.0.state.join("agent").exists());
        let t = Taste::load(&h.0);
        assert_eq!((t.lang, t.renamed, t.news), (Some(crate::lang::Lang::En), true, false));
        assert_eq!(h.get(".local/state/crew/trees/a/f"), "副本", "git 還會用原本的路徑找副本");
        assert!(!settle(&h.0), "只搬一次");
    }

    #[test]
    fn a_running_crew_is_left_alone() {
        let h = Home::new();
        h.put(".local/state/crew/state.json", "{}");
        let s = std::os::unix::net::UnixListener::bind(old_state(&h.0).join("node.sock")).unwrap();
        assert!(!settle(&h.0) && blocked(&h.0) && !h.0.state.exists());
        drop(s);
        assert!(!blocked(&h.0) && settle(&h.0));
    }

    #[test]
    fn only_our_own_skill_is_removed() {
        let h = Home::new();
        h.put(".agents/skills/crew/SKILL.md", "---\nname: crew\ndescription: x\n---\n");
        h.put(".claude/skills/crew/SKILL.md", "---\nname: crew-boat\n---\n");
        assert!(drop_skill(&h.0) && !drop_skill(&h.0));
        assert!(!h.0.home.join(".agents/skills/crew").exists());
        assert!(h.get(".claude/skills/crew/SKILL.md").contains("boat"));
        assert!(!old_hooks(&h.0));
        h.put(".claude/settings.json", r#"{"command":"crew signal done"}"#);
        assert!(old_hooks(&h.0));
    }

    #[test]
    fn demos_and_tests_never_touch_the_real_home() {
        let mut h = Home::new();
        h.put(".local/state/crew/state.json", "{}");
        h.0.state = h.0.home.join("elsewhere");
        assert!(!settle(&h.0) && h.0.home.join(".local/state/crew/state.json").exists());
    }
}
