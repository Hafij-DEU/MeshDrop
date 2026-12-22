//! The browser pages, as the TypeScript modules have them (guest/page.ts, guest/room-page.ts,
//! links/page.ts, watch/page.ts). `node scripts/export-pages.mjs` writes them to pages/;
//! test/rust-guest.test.ts checks that these copies equal the TypeScript ones.

/// A page: `{{TOKEN}}` in the HTML is replaced with the token.
#[derive(Clone, Copy)]
pub struct Page {
    pub html: &'static str,
    pub js: &'static str,
    pub css: &'static str,
}

macro_rules! page {
    ($n:literal) => {
        Page { html: include_str!(concat!("../pages/", $n, ".html")), js: include_str!(concat!("../pages/", $n, ".js")), css: include_str!(concat!("../pages/", $n, ".css")) }
    };
}

pub const GUEST_PAGE: Page = page!("guest");
pub const ROOM_PAGE: Page = page!("room");
pub const LINK_PAGE: Page = page!("link");
pub const WATCH_PAGE: Page = page!("watch");

pub const ALL: [(&str, Page); 4] = [("guest", GUEST_PAGE), ("room", ROOM_PAGE), ("link", LINK_PAGE), ("watch", WATCH_PAGE)];
