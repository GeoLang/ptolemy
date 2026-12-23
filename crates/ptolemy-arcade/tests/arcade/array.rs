// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use crate::common::{fails, gives};

#[tokio::test]
async fn array_builds_a_filled_array_or_copies_one() {
    assert_eq!(gives("Array(5)").await, "[,,,,]");
    assert_eq!(gives("Array(2, 'hello')").await, "[\"hello\",\"hello\"]");
    assert_eq!(gives("Array(3, 1)").await, "[1,1,1]");
    assert_eq!(gives("Array(0)").await, "[]");
    assert_eq!(gives("Array()").await, "[]");
    let people = "var people = [{'firstName': 'Jane'}, {'firstName': 'John'}];";
    assert_eq!(
        gives(&format!(
            "{people} var copy = Array(people); [people[0] == copy[0], people == copy]"
        ))
        .await,
        "[true,false]"
    );
    assert_eq!(
        gives(&format!("{people} var copy = Array(people, true); copy[0].firstName = 'Ann'; [people[0] == copy[0], people[0].firstName]")).await,
        "[false,\"Jane\"]"
    );
    assert!(fails("Array(-1)").await.contains("Array"));
    assert!(fails("Array(1.5)").await.contains("whole number"));
    assert!(fails("Array([1], 'yes')").await.contains("Boolean"));
    assert!(
        fails("var a = [1]; a[1] = a; Array(a, true)")
            .await
            .contains("contains itself")
    );
}

#[tokio::test]
async fn front_back_and_first_read_the_ends() {
    assert_eq!(
        gives("Back(['orange', 'purple', 'gray'])").await,
        "\"gray\""
    );
    assert_eq!(
        gives("Front(['orange', 'purple', 'gray'])").await,
        "\"orange\""
    );
    assert_eq!(
        gives("First(['orange', 'purple', 'gray'])").await,
        "\"orange\""
    );
    assert_eq!(gives("First([])").await, "");
    assert_eq!(gives("First(null)").await, "");
    assert!(fails("Back([])").await.contains("empty"));
    assert!(fails("Front([])").await.contains("empty"));
    assert!(fails("Front('abc')").await.contains("Front takes"));
}

#[tokio::test]
async fn count_gives_the_length_of_an_array() {
    assert_eq!(gives("Count([12,21,32,44,58,63])").await, "6");
    assert_eq!(gives("Count([])").await, "0");
    assert_eq!(gives("Count(null)").await, "0");
    assert!(fails("Count(5)").await.contains("Count takes"));
}

#[tokio::test]
async fn distinct_keeps_the_first_of_equal_values() {
    assert_eq!(
        gives("Distinct([1,1,2,1,1,2,2,3,4,5])").await,
        "[1,2,3,4,5]"
    );
    assert_eq!(
        gives("Distinct('high','medium','low',0,'high','high','low')").await,
        "[\"high\",\"medium\",\"low\",0]"
    );
    assert_eq!(gives("Distinct([1, '1', null, 1])").await, "[1,\"1\"]");
    assert_eq!(gives("Distinct()").await, "[]");
    assert_eq!(
        gives("var d = {'a': 1}; Count(Distinct([d, d, {'a': 1}]))").await,
        "2"
    );
}

#[tokio::test]
async fn erase_removes_in_place() {
    assert_eq!(
        gives("var colors = ['orange', 'purple', 'gray']; var r = Erase(colors, 1); [r, colors]")
            .await,
        "[,[\"orange\",\"gray\"]]"
    );
    assert_eq!(
        gives("var colors = ['orange', 'purple', 'gray']; Erase(colors, -1); colors").await,
        "[\"orange\",\"purple\"]"
    );
    assert!(fails("Erase(['a'], 1)").await.contains("outside"));
    assert!(fails("Erase([], 0)").await.contains("outside"));
    assert!(fails("Erase(['a'], 0.5)").await.contains("whole number"));
    assert!(fails("Erase(['a'])").await.contains("Erase takes"));
}

#[tokio::test]
async fn includes_and_index_of_compare_like_double_equals() {
    assert_eq!(
        gives("Includes(['orange', 'purple', 'gray'], 'purple')").await,
        "true"
    );
    assert_eq!(
        gives("Includes(['orange', 'purple', 'gray'], 'red')").await,
        "false"
    );
    assert_eq!(gives("Includes([10], '10')").await, "false");
    assert_eq!(gives("Includes([1, null], null)").await, "true");
    assert_eq!(
        gives("var num = [1,2,3,4]; return indexof(num, 3);").await,
        "2"
    );
    assert_eq!(gives("IndexOf([1,2,3], 9)").await, "-1");
    assert_eq!(gives("IndexOf([1,2,3], '2')").await, "-1");
    assert_eq!(
        gives("var d = {'a': 1}; [IndexOf([{'a': 1}, d], d), Includes([{'a': 1}], d)]").await,
        "[1,false]"
    );
    assert!(
        fails("Includes('abc', 'a')")
            .await
            .contains("Includes takes")
    );
    assert!(fails("IndexOf([1])").await.contains("IndexOf takes"));
}

#[tokio::test]
async fn insert_adds_in_place() {
    assert_eq!(
        gives("var colors = ['orange', 'purple', 'gray']; var r = Insert(colors, 1, 'yellow'); [r, colors]").await,
        "[,[\"orange\",\"yellow\",\"purple\",\"gray\"]]"
    );
    assert_eq!(
        gives("var colors = ['orange', 'purple', 'gray']; Insert(colors, -1, 'yellow'); colors")
            .await,
        "[\"orange\",\"purple\",\"yellow\",\"gray\"]"
    );
    assert_eq!(
        gives("var a = [1]; Insert(a, 1, 2); Insert(a, 0, 0); a").await,
        "[0,1,2]"
    );
    assert_eq!(gives("var a = [1]; Insert(a, -1, 0); a").await, "[0,1]");
    assert!(fails("Insert([1], 2, 0)").await.contains("outside"));
    assert!(fails("Insert([1], -2, 0)").await.contains("outside"));
}

#[tokio::test]
async fn pop_and_push_change_the_array() {
    assert_eq!(
        gives("var a = ['orange', 'purple', 'gray']; var last = Pop(a); [last, a]").await,
        "[\"gray\",[\"orange\",\"purple\"]]"
    );
    assert_eq!(
        gives("var a = ['orange', 'purple', 'gray']; var n = Push(a, 'red'); [n, a]").await,
        "[4,[\"orange\",\"purple\",\"gray\",\"red\"]]"
    );
    assert_eq!(gives("var a = []; var b = a; Push(b, 7); a").await, "[7]");
    assert!(fails("Pop([])").await.contains("empty"));
    assert!(fails("Push([])").await.contains("Push takes"));
    assert!(fails("Push('a', 1)").await.contains("Push takes"));
}

#[tokio::test]
async fn resize_grows_or_truncates_in_place() {
    let colors = "var colors = ['orange', 'purple', 'gray'];";
    assert_eq!(
        gives(&format!("{colors} Resize(colors, 5); colors")).await,
        "[\"orange\",\"purple\",\"gray\",,]"
    );
    assert_eq!(
        gives(&format!("{colors} Resize(colors, 5, 'red'); colors")).await,
        "[\"orange\",\"purple\",\"gray\",\"red\",\"red\"]"
    );
    assert_eq!(
        gives(&format!("{colors} var r = Resize(colors, 1); [r, colors]")).await,
        "[,[\"orange\"]]"
    );
    assert!(fails("Resize([1], -1)").await.contains("0 or more"));
    assert!(fails("Resize([1])").await.contains("Resize takes"));
}

#[tokio::test]
async fn reverse_returns_a_reversed_copy() {
    assert_eq!(
        gives("Reverse(['orange', 'purple', 'gray'])").await,
        "[\"gray\",\"purple\",\"orange\"]"
    );
    assert_eq!(gives("var a = [1, 2]; Reverse(a); a").await, "[1,2]");
    assert!(fails("Reverse('ab')").await.contains("Reverse takes"));
}

#[tokio::test]
async fn slice_copies_a_range() {
    let colors = "var c = ['orange', 'purple', 'gray', 'red', 'blue'];";
    assert_eq!(
        gives(&format!("{colors} Slice(c, 1, 3)")).await,
        "[\"purple\",\"gray\"]"
    );
    assert_eq!(
        gives(&format!("{colors} Slice(c, 3)")).await,
        "[\"red\",\"blue\"]"
    );
    assert_eq!(
        gives(&format!("{colors} Slice(c)")).await,
        "[\"orange\",\"purple\",\"gray\",\"red\",\"blue\"]"
    );
    assert_eq!(gives(&format!("{colors} Slice(c, -1)")).await, "[\"blue\"]");
    assert_eq!(
        gives(&format!("{colors} Slice(c, 1, -2)")).await,
        "[\"purple\",\"gray\"]"
    );
    assert_eq!(gives(&format!("{colors} Slice(c, 3, 1)")).await, "[]");
    assert_eq!(
        gives(&format!("{colors} Slice(c, 4, 10)")).await,
        "[\"blue\"]"
    );
    assert_eq!(
        gives(&format!(
            "{colors} var s = Slice(c, 0, 1); s[0] = 'x'; c[0]"
        ))
        .await,
        "\"orange\""
    );
    assert!(fails("Slice([1], 0.5)").await.contains("whole number"));
}

#[tokio::test]
async fn splice_joins_its_arguments() {
    assert_eq!(
        gives("Splice(['orange', 'purple'], 1, 2, 'red')").await,
        "[\"orange\",\"purple\",1,2,\"red\"]"
    );
    assert_eq!(gives("Splice([1,2], [3,4])").await, "[1,2,3,4]");
    assert_eq!(gives("Splice([[1]], 2)").await, "[[1],2]");
    assert_eq!(gives("Splice()").await, "[]");
    assert_eq!(gives("var a = [1]; Splice(a, 2); a").await, "[1]");
}

#[tokio::test]
async fn top_takes_the_first_items() {
    assert_eq!(gives("Top([ 43,32,19,0,3,55 ], 3)").await, "[43,32,19]");
    assert_eq!(gives("Top([1, 2], 5)").await, "[1,2]");
    assert_eq!(gives("Top([1, 2], 0)").await, "[]");
    assert!(fails("Top([1, 2], -1)").await.contains("0 or more"));
    assert!(fails("Top([1, 2])").await.contains("Top takes"));
}

#[tokio::test]
async fn map_filter_and_reduce_call_user_functions() {
    assert_eq!(
        gives("function toCelsius(f) { return (f - 32) * 5 / 9 } Map([212, 32, 50], toCelsius)")
            .await,
        "[100,0,10]"
    );
    assert_eq!(
        gives("function isEven(i) { return i % 2 == 0 } Filter([1,2,3,4,5], isEven)").await,
        "[2,4]"
    );
    let cities = "var cities = [{'name': 'Columbus', 'pop': 913921}, {'name': 'Cincinnati', 'pop': 307266},
                                {'name': 'Dayton', 'pop': 140343}, {'name': 'Cleveland', 'pop': 376599}];
                  function mostPopulated(city1, city2) { if (city1.pop > city2.pop) { return city1 } return city2 }";
    assert_eq!(
        gives(&format!("{cities} Reduce(cities, mostPopulated).name")).await,
        "\"Columbus\""
    );
    assert_eq!(
        gives(&format!(
            "{cities} Reduce(cities, mostPopulated, {{'name': 'Los Angeles', 'pop': 3898747}}).name"
        ))
        .await,
        "\"Los Angeles\""
    );
    assert!(fails("Map([1], 5)").await.contains("not a function"));
}

#[tokio::test]
async fn any_all_and_none_test_each_item() {
    let is_even = "function isEven(value) { return value % 2 == 0 }";
    assert_eq!(
        gives(&format!("{is_even} All([1,2,3,4,5], isEven)")).await,
        "false"
    );
    assert_eq!(
        gives(&format!("{is_even} All([2,4], isEven)")).await,
        "true"
    );
    assert_eq!(
        gives(&format!("{is_even} Any([1,2,3,4,5], isEven)")).await,
        "true"
    );
    assert_eq!(
        gives(&format!("{is_even} Any([1,3], isEven)")).await,
        "false"
    );
    assert_eq!(
        gives(&format!("{is_even} None([1,2,3,4,5], isEven)")).await,
        "false"
    );
    assert_eq!(
        gives(&format!("{is_even} None([1,3], isEven)")).await,
        "true"
    );
    assert_eq!(
        gives(&format!(
            "{is_even} [All([], isEven), Any([], isEven), None([], isEven)]"
        ))
        .await,
        "[true,false,true]"
    );
}

#[tokio::test]
async fn sort_orders_by_value_or_by_a_comparator() {
    assert_eq!(gives("Sort([3, 1, 2])").await, "[1,2,3]");
    assert_eq!(gives("Sort(['b', 'C', 'a'])").await, "[\"C\",\"a\",\"b\"]");
    assert_eq!(
        gives(
            "var people = [{'NAME': 'Sam', 'AGE': 25}, {'NAME': 'Bob', 'AGE': 27}, {'NAME': 'Emma', 'AGE': 24}];
             function compareAge(a, b) { if (a['AGE'] < b['AGE']) { return -1 } if (a['AGE'] > b['AGE']) { return 1 } return 0 }
             function nameOf(p) { return p.NAME }
             Map(Sort(people, compareAge), nameOf)"
        )
        .await,
        "[\"Emma\",\"Sam\",\"Bob\"]"
    );
}

#[tokio::test]
async fn sort_picks_one_order_for_the_whole_array() {
    assert_eq!(
        gives("Sort([Number('x'), 3, 1, 20, 100, null])").await,
        "[1,3,20,100,NaN,]"
    );
    assert_eq!(
        gives("Sort([1, 'a', 10, 9, '1a', '9a'])").await,
        "[1,10,\"1a\",9,\"9a\",\"a\"]"
    );
    assert_eq!(gives("Sort([3, {a: 1}, 1])").await, "[3,{\"a\":1},1]");
    assert_eq!(gives("Sort([[3], [1], [2]])").await, "[[3],[1],[2]]");
}

#[tokio::test]
async fn sort_of_many_mixed_numbers_and_nan_does_not_panic() {
    for other in ["Number('x')", "Text(i * 7 % 13)"] {
        let source = format!(
            "var a = []; for (var i = 0; i < 100; i++) {{ Push(a, (i * 37) % 101); Push(a, {other}) }}
             Count(Sort(a))"
        );
        assert_eq!(gives(&source).await, "200");
    }
}
