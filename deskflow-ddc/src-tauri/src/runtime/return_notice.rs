//! The text beside the menu bar icon after the controller took input and picture
//! back. It stays until the user clicks it.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReturnNotice {
    /// A switch failed.
    Returned,
    /// The connection was lost while input or picture was on the peer.
    Disconnected,
    /// Nobody knows whether the shared display is back.
    CheckInput,
}

impl ReturnNotice {
    pub fn label(self) -> &'static str {
        use crate::i18n::pick;
        match self {
            Self::Returned => pick("已返回 Mac", "Returned to Mac"),
            Self::Disconnected => pick("连接已断开", "Disconnected"),
            Self::CheckInput => pick("请检查显示器输入源", "Check display input"),
        }
    }
}

/// An error whose text is already in the log and in the main window.
#[derive(Debug)]
pub(super) struct Reported(pub(super) String);

impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Reported {}

impl Runtime {
    /// Logs a failed action unless the switch behind it has done so itself.
    pub async fn log_failure(&self, prefix: &str, error: &anyhow::Error) {
        if !error.is::<Reported>() {
            self.log("error", &format!("{prefix}{error:#}")).await;
        }
    }

    pub(crate) fn show_return_notice(&self, notice: ReturnNotice) {
        self.return_notice.send_replace(Some(notice));
    }

    pub fn current_return_notice(&self) -> Option<ReturnNotice> {
        *self.return_notice.borrow()
    }

    pub fn subscribe_return_notice(&self) -> watch::Receiver<Option<ReturnNotice>> {
        self.return_notice.subscribe()
    }

    pub fn dismiss_return_notice(&self) {
        self.return_notice
            .send_if_modified(|notice| notice.take().is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_follow_the_language() {
        let labels = || {
            [
                ReturnNotice::Returned,
                ReturnNotice::Disconnected,
                ReturnNotice::CheckInput,
            ]
            .map(ReturnNotice::label)
        };
        crate::i18n::set_locale("en");
        let english = labels();
        crate::i18n::set_locale("zh-CN");
        assert_eq!(
            english,
            ["Returned to Mac", "Disconnected", "Check display input"]
        );
        assert_eq!(labels(), ["已返回 Mac", "连接已断开", "请检查显示器输入源"]);
    }
}
