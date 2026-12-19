package app.airhand.android.controller

import app.airhand.android.core.DisplayInfo

internal const val ANNOTATION_SCALE = 10_000
internal const val DEFAULT_PEN_COLOR = 0xffdf40

internal data class AnnotationPoint(val x: Int, val y: Int)

/** 显示器名称和物理边界与 Windows 当前流匹配，原点可能为负。 */
internal data class AnnotationDisplay(val name: String, val x: Int, val y: Int, val width: Int, val height: Int) {
    companion object {
        fun from(display: DisplayInfo): AnnotationDisplay? =
            if (display.name.isBlank() || display.name.toByteArray().size > 128 ||
                display.width <= 0 || display.height <= 0
            ) null else AnnotationDisplay(display.name, display.x, display.y, display.width, display.height)
    }
}

internal sealed interface AnnotationOp {
    val display: AnnotationDisplay?

    data class Pen(
        override val display: AnnotationDisplay,
        val id: Int,
        val points: List<AnnotationPoint>,
        val color: Int,
    ) : AnnotationOp

    data class Undo(override val display: AnnotationDisplay, val id: Int) : AnnotationOp
    data class Clear(val through: Int) : AnnotationOp { override val display = null }
}

internal data class ViewingMode(
    val confirmed: Boolean? = null,
    val pending: Boolean? = null,
    val annotationReady: Boolean? = null,
    val annotationsDisabledByHost: Boolean = false,
    val hostWatching: Boolean = false,
    val revision: Long = 0,
    val generation: Int = 0,
) {
    val inputBlocked get() = confirmed == true || pending == true
    val annotationMode get() = confirmed == true || hostWatching
    val canAnnotate get() = annotationMode && pending == null && annotationReady == true && generation > 0

    fun capability(generation: Int, overlay: Boolean): ViewingMode {
        val available = generation > 0 && overlay
        return copy(
            generation = generation,
            annotationReady = available,
            revision = if (generation != this.generation || available != annotationReady) revision + 1 else revision,
        )
    }

    fun confirmed(enabled: Boolean) = copy(
        confirmed = enabled,
        pending = pending?.takeUnless { it == enabled },
        annotationReady = annotationReady.takeIf { enabled || hostWatching },
        revision = if (enabled != (confirmed == true)) revision + 1 else revision,
    )

    fun availability(available: Boolean, disabled: Boolean = false) = copy(
        annotationsDisabledByHost = disabled,
        annotationReady = available,
        revision = if (!available && annotationReady == true) revision + 1 else revision,
    )
}

internal data class AnnotationScreen(
    val displays: Set<AnnotationDisplay> = emptySet(),
    val current: AnnotationDisplay? = null,
    val switching: Boolean = false,
)
