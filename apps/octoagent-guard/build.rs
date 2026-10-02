//! Embeds the program icon (see `tools/build/icon_res.rs`); the notification-area icon is loaded
//! from it.

#[path = "../../tools/build/icon_res.rs"]
mod icon_res;

fn main() {
    icon_res::embed(
        std::path::Path::new("../../assets/brand/octoagent.ico"),
        "OctoAgent",
    );
}
