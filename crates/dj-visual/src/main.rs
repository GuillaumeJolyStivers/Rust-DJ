#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Processus des visuels, seul. L'application lance plutôt une copie d'elle-même ; ce programme sert
//! aux tests et aux intégrations qui ne le peuvent pas.

fn main() -> std::process::ExitCode {
    dj_visual::child::run(std::env::args_os().skip(1))
}
