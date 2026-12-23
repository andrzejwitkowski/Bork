// ops: @N@
// scalable: @N@
// mem-gib: 0.2
// steady: 0
// rlat: 0
// expect-off-stdout: 1001\n1002\n@N@\n
// expect-gc-stdout: 1001\n1002\n@N@\n
// expect-exit: 0
// check: noalloc
class Node {
    id: i32
    peer: Ref<Node>
}

fun main(): i32 {
    val n = 1000
    var left: Vec<Ref<Node>> = vecWithCapacity(n)
    var right: Vec<Ref<Node>> = vecWithCapacity(n)
    var i = 0
    while (i < n) {
        val a: ArenaRef<Node> = Node(i, None)
        val b: ArenaRef<Node> = Node(i + 10000, a)
        if val ar = a {
            ar.peer = b
        }
        left.push(a)
        right.push(b)
        i = i + 1
    }
    // Marker 1001 after preallocation; marker 1002 after reference updates only.
    println(1001)
    var r = 0
    while (r < @N@) {
        val idx = r - (r / n) * n
        val nextIdx = (idx + 1) - ((idx + 1) / n) * n
        val rNext = right.get(nextIdx)
        val rSame = right.get(idx)
        val item = left.get(idx)
        if val a = item {
            a.peer = move rNext
            a.peer = move rSame
        }
        r = r + 1
    }
    println(1002)
    println(r)
    return 0
}
