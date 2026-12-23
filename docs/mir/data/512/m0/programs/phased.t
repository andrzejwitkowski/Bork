// Stable-loop variant of repeat_decrement_big_live_graph (#498), run by `bench_adaptive_helper.py phases`.
// Not part of the 32-workload matrix. N (graph nodes) and REP (stable iterations) are independent.
// expect-off-stdout: 1001\n1002\n1000\n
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
    // Drain the generation produced while building, so the stable loop starts with nothing pending.
    var d = 0
    while (d < 8192) {
        d = d + 1
    }
    var r = 0
    println(1001)
    while (r < 1000) {
        var tmp: Ref<Node> = nodes.get(0)
        tmp = None
        r = r + 1
    }
    println(1002)
    println(r)
    return 0
}
