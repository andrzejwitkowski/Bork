class Node {
    id: i32
    next: Ref<Node>
    back: Ref<Node>
}
class Holder {
    nodes: Vec<Ref<Node>>
}
class Mid {
    id: i32
    node: Ref<Node>
}
class Mids {
    all: Vec<Ref<Mid>>
}
fun fill(h: &rw Mids, n: i32) {
    val ga: ArenaRef<Node> = Node(0 - 1, None, None)
    val gb: ArenaRef<Node> = Node(0 - 2, ga, None)
    if val g = ga {
        g.back = gb
    }
    var i = 0
    while (i < n) {
        val m: ArenaRef<Mid> = Mid(i, None)
        h.all.push(m)
        i = i + 1
    }
    i = 0
    while (i < n) {
        val r = h.all.get(i)
        if val m = r {
            val cur: ArenaRef<Node> = Node(i, None, None)
            m.node = cur
        }
        i = i + 1
    }
}
fun main(): i32 {
    var o = Mids(vecNew())
    fill(&rw o, @N@)
    println(o.all.len())
    return 0
}
