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
        val a: ArenaRef<Node> = Node(i, None, None)
        h.nodes.push(a)
        val b: ArenaRef<Node> = Node(i, a, None)
        h.nodes.push(b)
        var x: Ref<Node> = h.nodes.pop()
        x = None
        i = i + 1
    }
}
fun main(): i32 {
    var o = Holder(vecNew())
    build(&rw o, @N@)
    println(o.nodes.len())
    return 0
}
