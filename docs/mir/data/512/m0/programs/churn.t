// ops: @N@
// scalable: @N@
// mem-gib: 0.5
// steady: 0
// rlat: 0
// expect-off-stdout: @N@
// expect-gc-stdout: @N@
// expect-exit: 0
// check: churn
class Node {
    id: i32
    peer: Ref<Node>
}

fun main(): i32 {
    var i = 0
    while (i < @N@) {
        val a = Node(i, None)
        val b: ArenaRef<Node> = Node(i + 1, a)
        a.peer = b
        i = i + 1
    }
    var sp = 0
    while (sp < 8192) {
        sp = sp + 1
    }
    println(i)
    return 0
}
