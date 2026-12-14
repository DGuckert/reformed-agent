use super::*;
use crate::multiplex::{
    profile_is_parked, profile_is_standalone, profiles_to_serve, ServedSet, PARKED_MARKER,
};

#[test]
fn served_set_takes_valid_profile_folders_and_sorts_out_parked_and_standalone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    profile(root, "zeta", "model: {}\n", "");
    profile(root, "alpha", "", "TELEGRAM_BOT_TOKEN=x\n");
    let parked = profile(root, "parked", "model: {}\n", "");
    fs::write(parked.join(PARKED_MARKER), "").unwrap();
    profile(root, "solo", "gateway:\n  standalone: true\n", "");
    let both = profile(root, "both", "gateway: {standalone: yes}\n", "");
    fs::write(both.join(PARKED_MARKER), "").unwrap();
    fs::create_dir_all(root.join("profiles/empty")).unwrap();
    profile(root, "Upper", "model: {}\n", "");
    profile(root, "default", "model: {}\n", "");
    profile(root, "dot.ted", "model: {}\n", "");

    let set = profiles_to_serve(root).unwrap();
    assert_eq!(names(&set.served), ["default", "alpha", "zeta"]);
    assert_eq!(set.served[0].1, root);
    assert_eq!(set.served[1].1, root.join("profiles").join("alpha"));
    assert_eq!(names(&set.standalone), ["both", "solo"]);
    assert_eq!(names(&set.parked), ["parked"]);
    assert_eq!(set.invalid, ["Upper", "default", "dot.ted"]);
}

#[test]
fn overlay_files_such_as_aliases_json_are_not_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    profile(root, "work", "model: {}\n", "");
    fs::write(root.join("profiles/aliases.json"), "{}").unwrap();
    fs::write(root.join("profiles/work.yaml"), "model: {}\n").unwrap();
    fs::write(root.join("profiles/review.yaml"), "model: {}\n").unwrap();

    let set = profiles_to_serve(root).unwrap();
    assert_eq!(names(&set.served), ["default", "work"]);
    assert!(set.invalid.is_empty());
    assert!(set.standalone.is_empty() && set.parked.is_empty());
}

#[test]
fn a_missing_profiles_folder_serves_default_alone_and_an_unreadable_one_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert_eq!(
        profiles_to_serve(root).unwrap(),
        ServedSet {
            served: vec![("default".into(), root.to_path_buf())],
            ..ServedSet::default()
        }
    );
    fs::write(root.join("profiles"), "not a folder").unwrap();
    assert!(profiles_to_serve(root).is_err());
    assert!(plan_migration(root, &[], None).is_err());
}

#[test]
fn markers_come_from_the_profiles_own_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    assert!(!profile_is_standalone(home));
    assert!(!profile_is_parked(home));
    fs::write(home.join("config.yaml"), "gateway: {standalone: true}\n").unwrap();
    assert!(profile_is_standalone(home));
    fs::write(home.join("config.yaml"), "gateway: {standalone: false}\n").unwrap();
    assert!(!profile_is_standalone(home));
    // A config that does not load keeps the profile served, where the plan reports it.
    fs::write(
        home.join("config.yaml"),
        "gateway: {standalone: true}\nmax_turns: 0\n",
    )
    .unwrap();
    assert!(!profile_is_standalone(home));
    fs::write(home.join(PARKED_MARKER), "").unwrap();
    assert!(profile_is_parked(home));
}
