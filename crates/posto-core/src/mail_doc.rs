//! Structured, anti-spoofing HTML-to-Markdown conversion for mail bodies,
//! delegated to the shared [`mail_doc::mail_doc`] crate.

pub use mail_doc::mail_doc::{
    BUTTON_LANG, CARD_SURFACE, DEFAULT_BLOCK_PREFIX, FOOTNOTE_SURFACE, ICON_ROW_LANG, IMAGE_LANG,
    MailButton, MailDocConfig, MailIcon, MailIconRow, MailImage, MailRenderMode,
    plain_text_code_fence, to_markdown, to_markdown_with,
};
