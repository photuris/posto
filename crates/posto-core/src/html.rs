//! HTML sanitisation, HTML-to-Markdown rendering, and plain-text conversion,
//! delegated to the shared [`mail_doc::html`] crate.

#[doc(hidden)]
pub use mail_doc::html::count_cleans_on_thread;
pub use mail_doc::html::{
    RenderedMail, Sanitised, escape, reader, render_mail, render_mail_with, render_reader,
    render_reader_with, sanitize, to_text,
};
