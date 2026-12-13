package app.airhand.android.ui.session

import app.airhand.android.controller.AnnotationDisplay
import app.airhand.android.controller.AnnotationOp
import app.airhand.android.controller.AnnotationPoint
import app.airhand.android.controller.DEFAULT_PEN_COLOR

/** 主线程上的笔迹预览和发送队列。已经发出的点保留到撤销、清空或会话切换。 */
internal class SessionPen(
    private val send: (Long, AnnotationDisplay, AnnotationOp) -> Boolean,
    private val changed: () -> Unit,
) {
    class Stroke(val id: Int, val color: Int) {
        val points = ArrayList<AnnotationPoint>()
        var sent = 0
    }

    private var revision = -1L
    private var display: AnnotationDisplay? = null
    private var nextId = 0
    private val history = mutableMapOf<AnnotationDisplay, MutableList<Stroke>>()
    private var active: Stroke? = null
    val marks: List<Stroke> get() = history[display].orEmpty()
    val hasMarks get() = history.isNotEmpty()
    val ready get() = display != null
    var color = DEFAULT_PEN_COLOR

    fun configure(revision: Long, displays: Set<AnnotationDisplay>, display: AnnotationDisplay?) {
        val reset = revision != this.revision
        if (reset || display != this.display) discardPending()
        if (reset) {
            this.revision = revision
            history.clear()
            nextId = 0
        }
        history.keys.retainAll(displays)
        this.display = display
        changed()
    }

    fun start(point: AnnotationPoint): Boolean {
        finish()
        val target = display ?: return false
        val stroke = Stroke(++nextId, color)
        if (!send(revision, target, AnnotationOp.Pen(target, stroke.id, listOf(point), stroke.color))) return false
        stroke.points.add(point)
        stroke.sent = 1
        val strokes = history.getOrPut(target) { mutableListOf() }
        if (strokes.size == MAX_STROKES) strokes.removeAt(0)
        strokes.add(stroke)
        active = stroke
        changed()
        return true
    }

    fun add(point: AnnotationPoint) {
        val stroke = active ?: return
        if (stroke.points.size == MAX_POINTS || point == stroke.points.last()) return
        stroke.points.add(point)
        if (stroke.points.size - stroke.sent == MAX_BATCH) flush() else changed()
    }

    fun flush() {
        val stroke = active ?: return
        val target = display ?: return
        if (stroke.sent == stroke.points.size) return
        val points = stroke.points.subList(stroke.sent, stroke.points.size).toList()
        val op = AnnotationOp.Pen(target, stroke.id, points, stroke.color)
        if (send(revision, target, op)) stroke.sent = stroke.points.size else discardPending()
    }

    fun finish() {
        flush()
        active = null
    }

    private fun discardPending() {
        val stroke = active ?: return
        stroke.points.subList(stroke.sent, stroke.points.size).clear()
        active = null
        changed()
    }

    fun undo() {
        finish()
        val target = display ?: return
        val strokes = history[target] ?: return
        val stroke = strokes.last()
        if (!send(revision, target, AnnotationOp.Undo(target, stroke.id))) return
        strokes.removeAt(strokes.lastIndex)
        if (strokes.isEmpty()) history.remove(target)
        changed()
    }

    fun clear() {
        finish()
        val target = display ?: return
        if (!hasMarks || !send(revision, target, AnnotationOp.Clear)) return
        history.clear()
        changed()
    }

    private companion object {
        const val MAX_STROKES = 64
        const val MAX_POINTS = 2048
        const val MAX_BATCH = 64
    }
}
