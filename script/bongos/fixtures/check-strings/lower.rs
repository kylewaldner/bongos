// comment with Zed is skipped
fn f() {
    let a = "zed";
    let b = "zed_actions";
    let c = '"';
    let d = "ZED_TERM zeditor";
    let e: &'static str = "x";
    /* "Zed" nested /* "zed" */ still comment */
    let g = "open zed.dev";
}
