//! OctoAgent entry point.
#![windows_subsystem = "windows"]

fn main() -> anyhow::Result<()> {
    octoagent::run()
}
