// ops: 1000
// scalable: 1000
// mem-gib: 0.7
// steady: 0
// rlat: 0
// expect-off-stdout: 1002\n1000\n
// expect-gc-stdout: 1002\n1000\n
// expect-exit: 0
// check: live_at_1002==100001
class Node {
    id: i32
    next: Ref<Node>
    back: Ref<Node>
}

fun main(): i32 {
    val n = @N@
    var nodes: Vec<Ref<Node>> = vecWithCapacity(n)
    val first: Ref<Node> = Node(0, None, None)
    nodes.push(first)
    var i = 1
    while (i < n) {
        val prev = nodes.get(i - 1)
        val cur: ArenaRef<Node> = Node(i, prev, None)
        if val p = prev {
            p.back = cur
        }
        nodes.push(cur)
        i = i + 1
    }
    val tail = nodes.get(n - 1)
    val first0 = nodes.get(0)
    if val h = first0 {
        h.next = move tail
    }
    val tail2 = nodes.get(n - 1)
    val head0 = nodes.get(0)
    if val t = tail2 {
        t.back = move head0
    }
    var r = 0
    while (r < 1000) {
        var tmp: Ref<Node> = nodes.get(0)
        tmp = None
        r = r + 1
    }
    println(1002)
    println(r)
    return 0
}
