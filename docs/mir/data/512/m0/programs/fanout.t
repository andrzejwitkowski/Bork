// ops: 100001
// scalable: 0
// mem-gib: 0.7
// steady: 0
// rlat: 0
// expect-off-stdout: 100001
// expect-gc-stdout: 100001
// expect-exit: 0
// check: reclaim>=100001
class Node {
    id: i32
    parent: Ref<Node>
    child: Ref<Node>
}

fun makeFanout(n: i32) {
    val p: Ref<Node> = Node(0, None, None)
    var prev: ArenaRef<Node> = None
    var i = 0
    while (i < n) {
        val c: ArenaRef<Node> = Node(i + 1, p, prev)
        prev = c
        i = i + 1
    }
    if val pr = p {
        pr.child = prev
    }
}

fun main(): i32 {
    val n = @N@
    makeFanout(n)
    var sp = 0
    while (sp < 8192) {
        sp = sp + 1
    }
    println(n + 1)
    return 0
}
