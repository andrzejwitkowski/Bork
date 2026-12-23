// ops: 2*@N@
// scalable: @N@
// mem-gib: 0.1
// steady: 0
// rlat: 0
// expect-off-stdout: @N@
// expect-gc-stdout: @N@
// expect-exit: 0
// check: pair=op_ref_ctl metric=ref_update_ns_diff
class Node {
    id: i32
    peer: Ref<Node>
}

fun main(): i32 {
    val a: ArenaRef<Node> = Node(1, None)
    val b: ArenaRef<Node> = Node(2, a)
    if val ar = a {
        ar.peer = b
    }
    var i = 0
    var sum = 0
    while (i < @N@) {
        if val ar = a {
            ar.peer = b
            ar.peer = a
        }
        sum = sum + 1
        i = i + 1
    }
    println(sum)
    return 0
}
