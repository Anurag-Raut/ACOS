    use super::*;

    #[test]
    fn tree_size_records_then_fails_when_the_tree_grew() {
        assert!(
            eval_tree_size(8, None).result.passed,
            "record a non-empty tree"
        );
        assert!(
            !eval_tree_size(0, None).result.passed,
            "an empty tree is no baseline"
        );
        let base = ("before".to_string(), Some(8usize));
        assert!(eval_tree_size(8, Some(&base)).result.passed);
        assert!(
            eval_tree_size(5, Some(&base)).result.passed,
            "fewer nodes is fine"
        );
        let doubled = eval_tree_size(16, Some(&base));
        assert!(
            !doubled.result.passed,
            "a doubled tree (stale root) must fail"
        );
        assert!(doubled
            .result
            .diff
            .and_then(|d| d.detail)
            .unwrap()
            .contains("stale or doubled root"));
        let unknown = ("nope".to_string(), None);
        assert!(!eval_tree_size(1, Some(&unknown)).result.passed);
    }
