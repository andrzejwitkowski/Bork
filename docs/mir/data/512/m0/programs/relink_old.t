class Node {
    id: i32
    next: Ref<Node>
    back: Ref<Node>
}
class Holder {
    nodes: Vec<Ref<Node>>
}
fun build(h: &rw Holder, n: i32) {
    val first: Ref<Node> = Node(0, None, None)
    h.nodes.push(first)
    var i = 1
    while (i < n) {
        val prev = h.nodes.get(i - 1)
        val cur: ArenaRef<Node> = Node(i, prev, None)
        if val p = prev {
            p.back = cur
        }
        h.nodes.push(cur)
        i = i + 1
    }
}
fun main(): i32 {
    var o = Holder(vecNew())
    build(&rw o, @N@)
    var r = 0
    var at = 0
    while (r < @N@) {
        val x = o.nodes.get(at)
        val y = o.nodes.get(@N@ - 1 - at)
        if val p = x {
            p.back = move y
        }
        at = at + 7
        if (at >= @N@) {
            at = at - @N@
        }
        r = r + 1
    }
    println(r)
    return 0
}
