class Node {
    id: i32
    next: Ref<Node>
    back: Ref<Node>
}
class Holder {
    nodes: Vec<Ref<Node>>
}
class Outer {
    id: i32
    h: Ref<Holder>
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
fun make(n: i32): Ref<Outer> {
    var o = Holder(vecNew())
    build(&rw o, n)
    val keep: Ref<Holder> = move o
    return Outer(1, keep)
}
fun main(): i32 {
    val out: Ref<Outer> = make(@N@)
    var r = 0
    var at = 0
    while (r < @N@) {
        if val q = out {
            val inner = q.h
            if val h = inner {
                val x = h.nodes.get(at)
                val y = h.nodes.get(@N@ - 1 - at)
                if val p = x {
                    p.back = move y
                }
            }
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
