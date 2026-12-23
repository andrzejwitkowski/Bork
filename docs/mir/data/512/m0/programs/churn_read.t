class Node {
    id: i32
    next: Ref<Node>
    back: Ref<Node>
}
class Holder {
    nodes: Vec<Ref<Node>>
}
fun build(h: &rw Holder, n: i32) {
    val ga: ArenaRef<Node> = Node(0 - 1, None, None)
    val gb: ArenaRef<Node> = Node(0 - 2, ga, None)
    if val g = ga {
        g.back = gb
    }
    var i = 0
    while (i < n) {
        val cur: ArenaRef<Node> = Node(i, None, None)
        h.nodes.push(cur)
        i = i + 1
    }
    var r = 0
    var at = 0
    var sum = 0
    while (r < n) {
        val fresh: ArenaRef<Node> = Node(r, None, None)
        h.nodes.set(at, fresh)
        at = at + 7
        if (at >= n) {
            at = at - n
        }
        val old = h.nodes.get(at)
        if val x = old {
            sum = sum + 1
        }
        val old2 = h.nodes.get(n - 1 - at)
        if val y = old2 {
            sum = sum + 1
        }
        r = r + 1
    }
    println(sum)
}
fun main(): i32 {
    var o = Holder(vecNew())
    build(&rw o, @N@)
    println(o.nodes.len())
    return 0
}
