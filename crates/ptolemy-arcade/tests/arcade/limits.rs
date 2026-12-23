// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use ptolemy_arcade::value::to_text;
use ptolemy_arcade::{evaluate, parse};

use crate::common::{NoDatabase, globals};

const RUNS: &str = "ARCADE_SCRIPT_RUNS";
// tokio's worker threads have 2 MiB of stack, and callers use part of it
const STACK_BYTES: usize = 1024 * 1024;

fn outcome_of(source: &str, runs: usize) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let program = match parse(source) {
        Ok(program) => program,
        Err(e) => return format!("refused {e}"),
    };
    program.unsupported_functions();
    let mut outcome = String::new();
    for _ in 0..runs {
        let result = runtime.block_on(evaluate(&program, &globals(), &mut NoDatabase));
        outcome = match result.and_then(|value| to_text(&value)) {
            Ok(text) => format!("gave {text}"),
            Err(e) => format!("refused {e}"),
        };
    }
    outcome
}

#[test]
#[ignore = "the child process of the tests below"]
fn script_from_standard_input() {
    let mut source = String::new();
    std::io::stdin().read_to_string(&mut source).unwrap();
    let runs = std::env::var(RUNS).unwrap().parse().unwrap();
    let outcome = std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || outcome_of(&source, runs))
        .unwrap()
        .join()
        .unwrap();
    println!("outcome: {outcome}");
}

fn in_child(source: &str, runs: usize) -> String {
    let mut child = Command::new("sh")
        // a script that allocates past this aborts the child
        .args(["-c", "ulimit -v 1500000 && exec \"$0\" \"$@\""])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "limits::script_from_standard_input"])
        .args(["--ignored", "--nocapture", "--test-threads=1"])
        .env(RUNS, runs.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(source.as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let shown: String = source.chars().take(120).collect();
    assert!(
        output.status.success(),
        "{shown} ended the process with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let start = stdout.find("outcome: ").unwrap() + "outcome: ".len();
    stdout[start..].lines().next().unwrap().to_string()
}

fn refused(source: &str, limit: &str) {
    let outcome = in_child(source, 1);
    let shown: String = source.chars().take(120).collect();
    assert!(
        outcome.starts_with("refused") && outcome.contains(limit),
        "{shown} {outcome}"
    );
}

const MEMORY: &str = "of memory";
const BIG_TEXT: &str = "var s = 'aaaaaaaa'; for (var i = 0; i < 20; i++) { s += s }";

#[test]
fn an_array_length_past_the_memory_limit_is_refused() {
    refused("Array(1000000000000)", MEMORY);
    refused("Array(9007199254740991, 'x')", MEMORY);
    refused("var a = []; Resize(a, 1e12)", MEMORY);
    refused("var a = [1]; while (true) { a = Splice(a, a) }", MEMORY);
    refused("var a = []; while (true) { Push(a, 1) }", MEMORY);
    refused(
        "var a = []; var n = 0; while (true) { a[n] = n; n++ }",
        MEMORY,
    );
    refused(
        "var d = {}; var a = Array(1000000); var n = 0;
         while (true) { a = Slice(a); d['k' + n] = a; n++ }",
        MEMORY,
    );
}

#[test]
fn text_past_the_memory_limit_is_refused() {
    refused(
        "var s = 'aaaaaaaa'; for (var i = 0; i < 60; i++) { s += s }",
        MEMORY,
    );
    refused(
        "var s = 'aaaaaaaa'; for (var i = 0; i < 60; i++) { s = `${s}${s}` }",
        MEMORY,
    );
    refused(&format!("{BIG_TEXT} Replace(s, 'a', s)"), MEMORY);
    refused(&format!("{BIG_TEXT} Concatenate(Array(100000, s))"), MEMORY);
    refused(
        &format!("{BIG_TEXT} Concatenate(Array(100000, 'b'), s)"),
        MEMORY,
    );
    refused(
        &format!("{BIG_TEXT} Concatenate({}s)", "s,".repeat(5000)),
        MEMORY,
    );
    refused(&format!("{BIG_TEXT} `{}`", "${s}".repeat(5000)), MEMORY);
    refused(&format!("{BIG_TEXT} Split(s, '')"), MEMORY);
    refused(&format!("{BIG_TEXT} for (var c of s) {{ }}"), MEMORY);
    refused(&format!("{BIG_TEXT} for (var i in s) {{ }}"), MEMORY);
    refused(
        &format!(
            "{BIG_TEXT} var d = {{}}; for (var i = 0; i < 1000; i++) {{ d[Text(i)] = s }} UrlEncode(d)"
        ),
        MEMORY,
    );
    refused(
        &format!("{BIG_TEXT} Text(Date(2020, 1, 1), Replace(s, 'a', 'x'))"),
        MEMORY,
    );
}

#[test]
fn json_text_past_the_memory_limit_is_refused() {
    let numbers = "var s = '0,'; for (var i = 0; i < 23; i++) { s += s }";
    refused(&format!("{numbers} FromJSON('[' + s + '0]')"), MEMORY);
    refused(
        &format!("{numbers} Dictionary('{{\"a\":[' + s + '0]}}')"),
        MEMORY,
    );
    refused(
        &format!("{numbers} Feature('{{\"attributes\":{{\"a\":[' + s + '0]}}}}')"),
        MEMORY,
    );
    refused(
        &format!("{numbers} Point('{{\"x\":[' + s + '0]}}')"),
        MEMORY,
    );
}

#[test]
fn a_value_that_repeats_another_many_times_is_refused_as_text_and_as_a_copy() {
    let shared = "var a = [1]; for (var i = 0; i < 60; i++) { a = [a, a] }";
    refused(&format!("{shared} Text(a)"), MEMORY);
    refused(&format!("{shared} Array(a, true)"), MEMORY);
    refused(&format!("{shared} a"), MEMORY);
    refused(&format!("{shared} Polygon({{rings: a}})"), MEMORY);
    refused(&format!("{shared} Sort([a, 'b', a])"), MEMORY);
}

#[test]
fn many_values_that_each_fit_are_refused_together() {
    refused(
        "var kept = []; while (true) { var s = 'aaaaaaaa';
         for (var i = 0; i < 16; i++) { s += s } Push(kept, s) }",
        MEMORY,
    );
    refused(
        "function keep(n) { for (var v of big) { return keep(n + 1) } }
         var big = Array(1000000); keep(0)",
        MEMORY,
    );
}

#[test]
fn a_script_that_drops_what_it_makes_is_not_refused() {
    assert_eq!(
        in_child(
            "for (var i = 0; i < 2000; i++) { var a = Array(20000, 'x'); var s = Concatenate(a) }
             Count(s)",
            1
        ),
        "gave 20000"
    );
    assert_eq!(
        in_child(
            "var s = ''; for (var i = 0; i < 20000; i++) { s += 'x' } Count(s)",
            1
        ),
        "gave 20000"
    );
}

#[test]
fn a_deeply_nested_value_is_freed_without_ending_the_process() {
    assert_eq!(
        in_child(
            "var a = []; for (var i = 0; i < 200000; i++) { a = [a] } a = null; 'done'",
            1
        ),
        "gave done"
    );
    assert_eq!(
        in_child(
            "var a = []; var last = a;
             for (var i = 0; i < 200000; i++) { var next = {}; Push(last, next); last = [];
             next.inner = last } a = null; last = null; 'done'",
            1
        ),
        "gave done"
    );
    assert_eq!(
        in_child(
            "var f = Feature(null, 'n', 0);
             for (var i = 0; i < 100000; i++) { f = Feature(null, 'n', f) } f = null; 'done'",
            1
        ),
        "gave done"
    );
    refused(
        "var a = []; for (var i = 0; i < 200000; i++) { a = [a] } Array(a, true)",
        "nests deeper than",
    );
    refused(
        "var a = []; for (var i = 0; i < 200000; i++) { a = [a] } a",
        "nests deeper than",
    );
}

#[test]
fn a_value_that_contains_itself_is_freed_after_each_evaluation() {
    for source in [
        "var a = Array(500000); Push(a, a); 'done'",
        "var a = Array(500000); var d = {held: a}; Push(a, Feature(null, d)); 'done'",
        "var a = Array(500000); Push(a, a); Front([a])[-1][0] == null; 'done'",
    ] {
        assert_eq!(in_child(source, 300), "gave done");
    }
}

#[test]
fn deeply_nested_source_text_is_refused() {
    let count = 100_000;
    let nested = |open: &str, middle: &str, close: &str| {
        format!("{}{middle}{}", open.repeat(count), close.repeat(count))
    };
    for source in [
        nested("(", "1", ")"),
        nested("!", "true", ""),
        nested("-", "1", ""),
        nested("[", "", "]"),
        format!("var d = {}", nested("{a:", "1", "}")),
        nested("Abs(", "1", ")"),
        nested("[0][", "0", "]"),
        nested("`${", "1", "}`"),
        nested("{", "", "}"),
        nested("if (true) ", "1", ""),
        nested("while (true) ", "1", ""),
        nested("if (false) 1 else for (;;) ", "1", ""),
        format!("var a; {}1", "a = ".repeat(count)),
        nested("(", "", ""),
    ] {
        refused(&source, "nests deeper than");
    }
}

#[test]
fn source_text_below_the_nesting_limit_runs() {
    let count = 45;
    let nested = |open: &str, middle: &str, close: &str| {
        format!("{}{middle}{}", open.repeat(count), close.repeat(count))
    };
    for (source, value) in [
        (nested("1 + 1 * (", "0", ")"), "45"),
        (nested("[0][", "0", "]"), "0"),
        (nested("if (true) { ", "7", " }"), "7"),
        (nested("Number(`${", "1", "}`)"), "1"),
    ] {
        assert_eq!(in_child(&source, 1), format!("gave {value}"));
    }
}

#[test]
fn long_flat_source_text_runs() {
    let count = 100_000;
    assert_eq!(
        in_child(&format!("1{}", " + 1".repeat(count)), 1),
        "gave 100001"
    );
    assert_eq!(
        in_child(&format!("true{}", " && true".repeat(count)), 1),
        "gave true"
    );
    assert_eq!(
        in_child(&format!("false{}", " || false".repeat(count)), 1),
        "gave false"
    );
    assert_eq!(
        in_child(
            &format!("var a = []; Push(a, a); Count(a{})", "[0]".repeat(count)),
            1
        ),
        "gave 1"
    );
    assert_eq!(
        in_child(
            &format!(
                "if (false) {{ 1 }} {} else {{ 3 }}",
                "else if (false) { 2 }".repeat(10_000)
            ),
            1
        ),
        "gave 3"
    );
}

#[test]
fn deep_recursion_is_refused_before_the_stack_ends() {
    let brackets = |count: usize, middle: &str| {
        format!("{}{middle}{}", "Abs(-".repeat(count), ")".repeat(count))
    };
    let refusal = "deeper than";
    assert_eq!(
        in_child(
            "function f(n) { if (n == 0) { return 0 } return 1 + f(n - 1) } f(200)",
            1
        ),
        "gave 200"
    );
    refused("function f(n) { return f(n + 1) } f(0)", refusal);
    refused(
        &format!(
            "function f(n) {{ return {} }} f(0)",
            brackets(40, "f(n + 1)")
        ),
        refusal,
    );
    refused("function f(n) { return Map([n], f) } f(0)", refusal);
    refused(
        "function f(a, b) { return Sort([a, b], f) } f(0, 1)",
        refusal,
    );
    refused(
        "function f(n) { if (true) { for (var i of [1]) { while (true) { return IIf(true, f(n), 0) } } } } f(0)",
        refusal,
    );
}
