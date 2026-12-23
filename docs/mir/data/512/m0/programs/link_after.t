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
        h.nodes.push(cur)
        if val p = prev {
            p.back = cur
        }
        i = i + 1
    }
}
fun main(): i32 {
    var o = Holder(vecNew())
    build(&rw o, @N@)
    println(o.nodes.len())
    return 0
}
