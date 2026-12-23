class Node {
    id: i32
    next: Ref<Node>
    back: Ref<Node>
}
class Holder {
    nodes: Vec<Ref<Node>>
}
fun build(h: &rw Holder, n: i32) {
    var i = 0
    while (i < n) {
        val cur: ArenaRef<Node> = Node(i, None, None)
        h.nodes.push(cur)
        if (i - (i / 10) * 10 == 0) {
            val a: ArenaRef<Node> = Node(i, None, None)
            val b: ArenaRef<Node> = Node(i, a, None)
            if val x = a {
                x.back = b
            }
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
