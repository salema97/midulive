// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Midulive: alternativa nativa a OBS para macOS. Todo el código `unsafe` (FFI con
//! los frameworks del sistema) vive en `crates/platform`, tras APIs seguras.
#![forbid(unsafe_code)]

#[macro_use]
mod i18n;
mod config;
mod engine;
mod logging;
mod oauth;
mod obs_import;
mod selftest;
mod twitch;
mod update;
mod youtube;
mod ui;

fn main() {
    logging::init();
    log::info!(
        "Midulive {} · Windows · {}",
        env!("CARGO_PKG_VERSION"),
        std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default(),
    );
    let args: Vec<String> = std::env::args().collect();
    if flag(&args, "--import-obs") {
        std::process::exit(obs_import::cli(&args));
    }
    if flag(&args, "--selftest") {
        // La prueba corre en un hilo y termina el proceso al acabar
        // (`process::exit` dentro de `selftest::run`).
        let selftest_thread = std::thread::spawn(move || std::process::exit(selftest::run(&args)));
        let _ = selftest_thread.join();
        return;
    }
    ui::run();
}

/// ¿Está la opción `name` entre los argumentos?
fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// El valor de la opción `name` (el argumento que la sigue).
fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}
