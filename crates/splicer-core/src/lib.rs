//! Choicer Splicer core: find The Choicer Voicer dubs, align user sources, and plan ffmpeg renders.
//! The game's own files are only ever read, never written.

pub mod align;
pub mod ffmpeg;
pub mod game;
pub mod models;
pub mod packmaker;
pub mod render;
pub mod run;
pub mod separate;
