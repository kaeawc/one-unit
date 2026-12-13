#[test]
fn fails() {
    assert_eq!(fixture::answer(), 41);
}

#[test]
#[ignore = "on purpose"]
fn ignored() {}

#[test]
fn aborts() {
    std::process::abort();
}

#[test]
fn counts_for_itself() {
    println!("running 0 tests");
}
