//! GET resources compiled into the image. Access is checked by transport.
#[cfg(feature = "f1-local")]
include!("sta_versions.rs");
#[cfg(not(feature = "f1-local"))]
pub(super) fn versioned(_: &str) -> Option<&'static str> { None }
pub(super) fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    const JS: &str = "text/javascript";
    Some(match versioned(path).unwrap_or(path) {
        #[cfg(feature = "f1-local")]
        "/theme.js" => (JS, include_bytes!("../../web/f1/theme.js")),
        #[cfg(not(feature = "f1-local"))]
        "/" => ("text/html", include_bytes!("../../web/index.html")),
        #[cfg(feature = "f1-local")]
        "/" => ("text/html", include_bytes!("../../web/f1/index.html")),
        "/setup" => ("text/html", include_bytes!("../../web/setup.html")),
        #[cfg(not(feature = "f1"))]
        "/setup.js" => (JS, include_bytes!("../../web/setup.js")),
        #[cfg(feature = "f1")]
        "/setup.js" => (JS, include_bytes!("../../web/f1/setup.js")),
        #[cfg(not(feature = "f1-local"))]
        "/system" | "/settings" => ("text/html", include_bytes!("../../web/system.html")),
        #[cfg(feature = "f1-local")]
        "/system" | "/settings" => ("text/html", include_bytes!("../../web/f1/system.html")),
        #[cfg(not(feature = "f1-local"))]
        "/readings" | "/history" => ("text/html", include_bytes!("../../web/history.html")),
        #[cfg(feature = "f1-local")]
        "/readings" | "/history" => ("text/html", include_bytes!("../../web/f1/history.html")),
        "/icon.svg" => ("image/svg+xml", include_bytes!("../../web/icon.svg")),
        "/gateway.css" => ("text/css", include_bytes!("../../web/gateway.css")),
        #[cfg(not(feature = "f1-local"))]
        "/gateway.js" => (JS, include_bytes!("../../web/gateway.js")),
        #[cfg(feature = "f1-local")]
        "/gateway.js" => (JS, include_bytes!("../../web/f1/gateway.js")),
        #[cfg(not(feature = "f1-local"))]
        "/stream.js" => (JS, include_bytes!("../../web/stream.js")),
        #[cfg(feature = "f1-local")]
        "/stream.js" => (JS, include_bytes!("../../web/f1/stream.js")),
        #[cfg(feature = "f1-local")]
        "/full.js" => (JS, include_bytes!("../../web/f1/full.js")),
        #[cfg(feature = "f1-local")]
        "/sha256.js" => (JS, include_bytes!("../../web/f1/sha256.js")),
        "/freshness.js" => (JS, include_bytes!("../../web/freshness.js")),
        "/measure" | "/series" => ("text/html", include_bytes!("../../web/measure.html")),
        "/ui-theme.css" => ("text/css", include_bytes!("../../web/ui-theme.css")),
        "/measure.css" => ("text/css", include_bytes!("../../web/measure.css")),
        "/measure.js" => (JS, include_bytes!("../../web/measure.js")),
        "/measure_form.js" => (JS, include_bytes!("measure_form.js")),
        _ => return None,
    })
}

// Both socket lanes use the same allowlist after normal STA authorization.
// Unrecognized versions cannot select an embedded gzip representation.
#[cfg(feature = "f1-local")]
pub(super) fn representation(path: &str, original: &'static [u8], request: &[u8])
    -> (&'static [u8], &'static str)
{
    let packed: &'static [u8] = match versioned(path).unwrap_or(path) {
        "/" => include_bytes!(concat!(env!("OUT_DIR"), "/packed/index.html.gz")),
        "/theme.js" => include_bytes!(concat!(env!("OUT_DIR"), "/packed/theme.js.gz")),
        "/gateway.js" => include_bytes!(concat!(env!("OUT_DIR"), "/packed/gateway.js.gz")),
        "/gateway.css" => include_bytes!(concat!(env!("OUT_DIR"), "/packed/gateway.css.gz")),
        "/ui-theme.css" => include_bytes!(concat!(env!("OUT_DIR"), "/packed/ui-theme.css.gz")),
        "/stream.js" => include_bytes!(concat!(env!("OUT_DIR"), "/packed/stream.js.gz")),
        "/freshness.js" => include_bytes!(concat!(env!("OUT_DIR"), "/packed/freshness.js.gz")),
        _ => return (original,""),
    };
    if super::history_gzip::accepts(request) {
        (packed,"Vary: Accept-Encoding\r\nContent-Encoding: gzip\r\n")
    } else {
        (original,"Vary: Accept-Encoding\r\n")
    }
}

#[test]
fn profile_assets_match_gateway_routes() {
    let get = |path| core::str::from_utf8(asset(path).unwrap().1).unwrap();
    let local = cfg!(feature = "f1-local");
    assert_eq!(get("/").contains("/system#delivery"), !local);
    assert_eq!(get("/system").contains("pgEditor"), !local);
    assert_eq!(get("/gateway.js").contains("/api/pg/"), !local);
    assert!(get("/gateway.js").contains("/api/v1/losses"));
    assert_eq!(get("/history").contains("deliveryCsv"), !local);
    assert_eq!(get("/gateway.js").contains("/api/v1/history?kind=1"), local);
    assert_eq!(get("/stream.js").contains("F1-history-1"), local);
    assert!(get("/system").contains("id=\"station\""));
}
