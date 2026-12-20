// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Notification settings as resolved for the current device and host.
use tauminus_domain::HostId;
use tauminus_domain::settings::{Value, ValueSource};

/// Transfer outcomes shown by the device. Warning details stay in the queue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferNotice {
    Completed,
    CompletedWithWarning,
    Failed,
}

/// Whether a device may show this kind of OS notification for a host.
#[must_use]
pub fn permitted(
    book: &crate::settings::SettingsBook,
    setting: &str,
    host: Option<&HostId>,
) -> bool {
    let enabled = |id: &str| matches!(book.get(id, host), Ok((Value::Bool(true), _)));
    enabled(setting)
        && enabled("notify.os")
        && !enabled("notify.quiet")
        && !(host.is_some()
            && matches!(
                book.get("notify.mute", host),
                Ok((Value::Bool(true), ValueSource::Host))
            ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{MemorySettingsStore, SettingsBook};
    use crate::state::MemoryStateStore;
    use std::sync::Arc;
    use tauminus_domain::settings::{Registry, Scope};

    #[tokio::test]
    async fn quiet_and_host_mute_use_current_scoped_settings_for_every_notification_kind() {
        let book = SettingsBook::open(
            Registry::builtin(),
            Arc::new(MemorySettingsStore::new()),
            Arc::new(MemoryStateStore::new()),
        )
        .await
        .unwrap();
        let muted = HostId::parse("one").unwrap();
        let other = HostId::parse("two").unwrap();
        book.write(
            &Scope::Host(muted.clone()),
            "notify.mute",
            Value::Bool(true),
        )
        .await
        .unwrap();
        // The OS channel requires explicit opt-in, even for enabled categories.
        for setting in [
            "notify.os",
            "notify.connection",
            "notify.transfer",
            "notify.install",
            "notify.input",
            "notify.interrupted",
            "notify.failed",
            "notify.completed",
        ] {
            assert!(!permitted(&book, setting, None));
            assert!(!permitted(&book, setting, Some(&other)));
        }
        book.write(&Scope::App, "notify.os", Value::Bool(true))
            .await
            .unwrap();
        assert_eq!(
            permitted(&book, "notify.transfer", Some(&other)),
            !cfg!(windows)
        );
        book.write(&Scope::App, "notify.transfer", Value::Bool(true))
            .await
            .unwrap();
        for setting in [
            "notify.input",
            "notify.failed",
            "notify.interrupted",
            "notify.transfer",
            "notify.connection",
            "notify.install",
        ] {
            assert!(!permitted(&book, setting, Some(&muted)));
            assert!(permitted(&book, setting, Some(&other)));
        }
        assert!(!permitted(&book, "notify.completed", Some(&other)));
        book.write(
            &Scope::Host(other.clone()),
            "notify.completed",
            Value::Bool(true),
        )
        .await
        .unwrap();
        assert!(permitted(&book, "notify.completed", Some(&other)));
        book.write(&Scope::App, "notify.quiet", Value::Bool(true))
            .await
            .unwrap();
        assert!(!permitted(&book, "notify.input", Some(&other)));
        assert!(!permitted(&book, "notify.failed", None));
        book.write(&Scope::App, "notify.quiet", Value::Bool(false))
            .await
            .unwrap();
        book.write(&Scope::App, "notify.os", Value::Bool(false))
            .await
            .unwrap();
        assert!(!permitted(&book, "notify.install", Some(&other)));
    }
}
