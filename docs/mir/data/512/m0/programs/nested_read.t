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
fun main(): i32 {
    var o = Holder(vecNew())
    build(&rw o, @N@)
    val keep: Ref<Holder> = move o
    val out: ArenaRef<Outer> = Outer(1, keep)
    var r = 0
    var at = 0
    var sum = 0
    while (r < @N@) {
        if val q = out {
            val inner = q.h
            if val h = inner {
                val x = h.nodes.get(at)
                if val y = x {
                    sum = sum + 1
                }
            }
        }
        at = at + 7
        if (at >= @N@) {
            at = at - @N@
        }
        r = r + 1
    }
    println(sum)
    return 0
}
