// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Adapters to public developer services over HTTPS (ADR 0036): GitHub owner
//! avatars for the project tree ([`GithubAvatars`]), kept in the app cache
//! directory ([`DiskAvatarCache`]), and the newest release of an agent CLI's
//! npm package for the dependency check ([`NpmReleases`]).

mod cache;
mod github;
mod npm;

pub use cache::DiskAvatarCache;
pub use github::{AVATAR_HOST, GithubAvatars, avatar_url, redirect_allowed};
pub use npm::{NpmReleases, dist_tags_url};
