// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_arcade::{FeatureSetName, Value, parse};

use crate::common::{evaluate_with, fails, gives, globals, run};

#[tokio::test]
async fn a_variable_declared_in_a_block_is_visible_after_it() {
    assert_eq!(gives("if (true) { var x = 5 } x").await, "5");
    assert_eq!(
        gives("for (var i = 0; i < 3; i++) { var last = i } last").await,
        "2"
    );
}

#[tokio::test]
async fn an_if_condition_that_is_not_a_boolean_raises() {
    assert!(fails("if (1) { 2 }").await.contains("Boolean"));
    assert!(fails("if ('true') { 2 }").await.contains("Boolean"));
    assert!(fails("var a = 1 && true").await.contains("Boolean"));
}

#[tokio::test]
async fn loops_over_numbers_indices_keys_and_values() {
    assert_eq!(
        gives("var s = 0; for (var i = 1; i <= 4; i++) { s += i } return s").await,
        "10"
    );
    assert_eq!(
        gives("var a = ['x','y']; var k = []; for (var i in a) { k[i] = i } return k").await,
        "[0,1]"
    );
    assert_eq!(
        gives("var d = {'a': 1, 'b': 2}; var t = ''; for (var k in d) { t += k } return t").await,
        "\"ab\""
    );
    assert_eq!(
        gives("var t = ''; for (var v of ['p', 'q']) { t += v } return t").await,
        "\"pq\""
    );
}

#[tokio::test]
async fn while_break_and_continue() {
    assert_eq!(
        gives(
            "var i = 0; var s = 0;
             while (true) { i++; if (i > 5) { break } if (i % 2 == 0) { continue } s += i }
             return s"
        )
        .await,
        "9"
    );
}

#[tokio::test]
async fn functions_have_local_scope_and_read_globals() {
    assert_eq!(
        gives("var base = 10; function add(n) { var local = n + base; return local } add(5)").await,
        "15"
    );
    assert!(
        fails("function f() { var inner = 1; return inner } f(); inner")
            .await
            .contains("inner")
    );
    assert!(
        fails("function f(a) { return a } f(1, 2)")
            .await
            .contains("2")
    );
}

#[tokio::test]
async fn the_last_executed_statement_is_returned_without_return() {
    assert_eq!(gives("var x = 4; x * 2").await, "8");
    assert_eq!(gives("if (false) { 1 } else { 'no' }").await, "\"no\"");
    assert_eq!(gives("return 1; 2").await, "1");
}

#[tokio::test]
async fn text_template_literals_and_escapes() {
    assert_eq!(gives(r#""say \"hi\"""#).await, r#""say \"hi\"""#);
    assert_eq!(
        gives("var n = 3; `${n} + 1 = ${n + 1}`").await,
        "\"3 + 1 = 4\""
    );
    assert_eq!(gives("`a${'{'}b`").await, "\"a{b\"");
}

#[tokio::test]
async fn dictionaries_read_keys_without_regard_to_case() {
    assert_eq!(
        gives("var d = {'Name': 'x'}; d.NAME + d['name']").await,
        "\"xx\""
    );
    assert_eq!(
        gives("var d = {'Name': 'x'}; d.name = 'y'; d").await,
        "{\"Name\":\"y\"}"
    );
    assert!(fails("var d = {}; d.missing").await.contains("missing"));
}

#[tokio::test]
async fn safe_access_reads_null() {
    assert!(run("var d = null; d?.name").await.is_null());
    assert!(run("var d = {}; d?.name").await.is_null());
    assert!(run("var d = null; d?.['name']").await.is_null());
    assert!(fails("var d = null; d.name").await.contains("null"));
}

#[tokio::test]
async fn identifiers_and_function_names_are_not_case_sensitive() {
    assert_eq!(gives("var Total = 2; TOTAL + total").await, "4");
    assert_eq!(
        gives("function Double(n) { return n * 2 } DOUBLE(3)").await,
        "6"
    );
    assert_eq!(
        gives("VAR x = TRUE; IF (x) { RETURN 1 } ELSE { RETURN 2 }").await,
        "1"
    );
}

#[tokio::test]
async fn equality_never_coerces() {
    assert_eq!(gives("10 == '10'").await, "false");
    assert_eq!(gives("10 != '10'").await, "true");
    assert_eq!(gives("null == null").await, "true");
    assert_eq!(gives("1 == true").await, "false");
}

#[tokio::test]
async fn ordering_turns_text_into_a_number_beside_a_number() {
    assert_eq!(gives("'10' > 9").await, "true");
    assert_eq!(gives("'10' > '9'").await, "false");
    assert_eq!(gives("'abc' < 1").await, "false");
}

#[tokio::test]
async fn arrays_and_dictionaries_compare_by_reference() {
    assert_eq!(gives("[1] == [1]").await, "false");
    assert_eq!(gives("var a = [1]; var b = a; a == b").await, "true");
    assert_eq!(gives("var d = {'a': 1}; d == {'a': 1}").await, "false");
}

#[tokio::test]
async fn operators() {
    assert_eq!(gives("7 % 3 + 2 * 3 - 1").await, "6");
    assert_eq!(gives("'a' + 1").await, "\"a1\"");
    assert_eq!(gives("var i = 1; var j = i++; [i, j]").await, "[2,1]");
    assert_eq!(gives("var i = 1; var j = --i; [i, j]").await, "[0,0]");
    assert_eq!(gives("var x = 6; x /= 4; x").await, "1.5");
    assert_eq!(
        gives("[5 & 3, 5 | 3, 5 ^ 3, ~5, 1 << 4, -16 >> 2, -16 >>> 28]").await,
        "[1,7,6,-6,16,-4,15]"
    );
    assert_eq!(gives("!false && (true || false)").await, "true");
    assert_eq!(gives("-'3' + +'2'").await, "-1");
}

#[tokio::test]
async fn comments_are_skipped() {
    assert_eq!(
        gives("// first\nvar x = 1 /* inline */ + 1\nx // last").await,
        "2"
    );
}

#[tokio::test]
async fn arrays_index_from_either_end_and_grow_at_their_length() {
    assert_eq!(gives("var a = [1, 2, 3]; [a[0], a[-1]]").await, "[1,3]");
    assert_eq!(gives("var a = [1]; a[1] = 2; a").await, "[1,2]");
    assert!(fails("var a = [1]; a[3]").await.contains("outside"));
}

#[tokio::test]
async fn globals_are_read_and_never_assigned() {
    let globals = globals().with("$feature", Value::Number(3.0));
    let value = evaluate_with("$FEATURE + 1", &globals).await.unwrap();
    assert!(matches!(value, Value::Number(n) if n == 4.0));
    let error = evaluate_with("$feature = 1", &globals).await.unwrap_err();
    assert!(error.to_string().contains("cannot be assigned"), "{error}");
}

#[tokio::test]
async fn a_runaway_loop_ends() {
    assert!(fails("while (true) { }").await.contains("loop steps"));
}

#[test]
fn parse_errors_carry_the_line_and_column() {
    let error = parse("var x = 1\nvar y = (2 + ;").unwrap_err();
    assert_eq!((error.line, error.column), (2, 14), "{error}");
    let error = parse("var s = 'open").unwrap_err();
    assert_eq!((error.line, error.column), (1, 9), "{error}");
}

#[test]
fn unsupported_functions_lists_names_outside_the_subset() {
    let program = parse(
        "function Local(x) { return x }
         var n = NextSequenceValue('seq');
         Local(Upper('a')) + Hash('b') + Count($layer)",
    )
    .unwrap();
    assert_eq!(
        program.unsupported_functions(),
        vec!["NextSequenceValue", "Hash", "$layer"]
    );
}

#[test]
fn feature_set_names_reads_each_title_argument() {
    let program = parse(
        "var a = FeatureSetByName($datastore, '{6B616E1A-1F14-44C6-A17D-0E8D88FF52F3}', ['*']);
         var name = 'pipes';
         var b = FeatureSetByName($datastore, name);",
    )
    .unwrap();
    assert_eq!(
        program.feature_set_names(),
        vec![
            FeatureSetName::Literal("{6B616E1A-1F14-44C6-A17D-0E8D88FF52F3}".into()),
            FeatureSetName::NotLiteral,
        ]
    );
}

#[test]
fn relationship_names_reads_each_name_and_marks_a_function_passed_as_a_callback() {
    let program = parse(
        "var a = FeatureSetByRelationshipName($feature, 'inspections');
         var b = featuresetbyrelationshipname($feature, 'to' + 'owner');
         Reduce(['hidden'], FeatureSetByRelationshipName, $feature);
         FeatureSetByName($datastore, 'pipes');",
    )
    .unwrap();
    assert_eq!(
        program.relationship_names(),
        vec![
            FeatureSetName::Literal("inspections".into()),
            FeatureSetName::NotLiteral,
            FeatureSetName::NotLiteral,
        ]
    );
}

#[tokio::test]
async fn iif_when_and_decode_evaluate_only_the_picked_branch() {
    assert_eq!(
        gives("var a = []; IIf(Count(a) > 0, a[0], 'none')").await,
        "\"none\""
    );
    assert_eq!(
        gives("var a = []; When(false, a[0], true, 'b', a[1])").await,
        "\"b\""
    );
    assert_eq!(
        gives("var a = []; Decode(1, 1, 'one', a[0])").await,
        "\"one\""
    );
}

#[tokio::test]
async fn infinity_nan_and_pi_are_constants() {
    assert_eq!(gives("IsNan(NaN)").await, "true");
    assert_eq!(gives("Infinity > 1e308").await, "true");
    assert_eq!(gives("Round(PI, 4)").await, "3.1416");
}

#[tokio::test]
async fn a_built_in_function_can_be_passed_as_an_argument() {
    assert_eq!(gives("All(['', null], IsEmpty)").await, "true");
    assert_eq!(gives("Map(['a', 'b'], Upper)").await, "[\"A\",\"B\"]");
}

#[tokio::test]
async fn sort_orders_mixed_values_by_their_text_and_nulls_last() {
    assert_eq!(gives("Sort([10, 2, 1])").await, "[1,2,10]");
    assert_eq!(
        gives("Sort([1, 'a', '$', 'A'])").await,
        "[\"$\",1,\"A\",\"a\"]"
    );
    assert_eq!(gives("Sort([null, 2, 1])").await, "[1,2,]");
}

#[tokio::test]
async fn a_value_that_holds_itself_raises_instead_of_recursing() {
    assert!(
        fails("var a = []; Push(a, a); Text(a)")
            .await
            .contains("contains itself")
    );
}
