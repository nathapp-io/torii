use super::*;

fn raw(key: Option<u32>, project: Option<u32>, body: Option<u64>) -> RawLoad {
    RawLoad {
        parallel_per_key: key,
        parallel_per_project: project,
        body_memory_mb: body,
    }
}

#[test]
fn nothing_is_capped_until_the_file_says_so() {
    let load = read(None).unwrap();

    assert_eq!(load.parallel_per_key, None);
    assert_eq!(load.parallel_per_project, None);
    assert_eq!(load.body_memory, 512 * 1024 * 1024);
}

#[test]
fn values_at_the_ends_of_their_range_are_taken() {
    let least = read(Some(raw(Some(1), Some(1), Some(32)))).unwrap();
    let most = read(Some(raw(Some(4096), Some(4096), Some(65536)))).unwrap();

    assert_eq!(least.parallel_per_key, Some(1));
    assert_eq!(least.parallel_per_project, Some(1));
    assert_eq!(least.body_memory, 32 * 1024 * 1024);
    assert_eq!(most.parallel_per_key, Some(4096));
    assert_eq!(most.body_memory, 65536 * 1024 * 1024);
}

#[test]
fn a_value_out_of_range_names_its_setting_and_not_the_value() {
    let cases = [
        (raw(Some(0), None, None), "load.parallel_per_key"),
        (raw(Some(4097), None, None), "load.parallel_per_key"),
        (raw(None, Some(0), None), "load.parallel_per_project"),
        (raw(None, Some(4097), None), "load.parallel_per_project"),
        (raw(None, None, Some(31)), "load.body_memory_mb"),
        (raw(None, None, Some(65537)), "load.body_memory_mb"),
    ];
    for (raw, name) in cases {
        let error = read(Some(raw)).unwrap_err().to_string();

        assert!(error.contains(name), "{error}");
        assert!(
            !error.contains("4097") && !error.contains("65537"),
            "{error}"
        );
    }
}
