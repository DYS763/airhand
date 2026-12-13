package app.airhand.android.ui.session

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.Undo
import androidx.compose.material.icons.outlined.Brush
import androidx.compose.material.icons.outlined.Colorize
import androidx.compose.material.icons.outlined.DeleteOutline
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconToggleButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import app.airhand.android.R
import app.airhand.android.controller.DEFAULT_PEN_COLOR
import java.util.Locale
import kotlin.math.roundToInt

@Composable
internal fun PenToolbar(view: RemoteView, modifier: Modifier = Modifier) {
    val pen = view.penUi
    var palette by remember { mutableStateOf(false) }
    Column(modifier, horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (pen.tool == RemoteView.PenTool.PICK) {
            Surface(shape = CircleShape, color = MaterialTheme.colorScheme.surfaceContainerHigh) {
                Text(
                    stringResource(if (pen.pickFailed) R.string.pen_pick_failed else R.string.pen_pick_hint),
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                    style = MaterialTheme.typography.labelMedium,
                )
            }
        }
        Surface(shape = CircleShape, color = MaterialTheme.colorScheme.surfaceContainerHigh, shadowElevation = 3.dp) {
            Row(Modifier.padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                val toggleColors = IconButtonDefaults.iconToggleButtonColors(
                    checkedContainerColor = MaterialTheme.colorScheme.primaryContainer,
                    checkedContentColor = MaterialTheme.colorScheme.onPrimaryContainer,
                )
                IconToggleButton(
                    checked = pen.tool == RemoteView.PenTool.DRAW,
                    enabled = pen.ready,
                    onCheckedChange = { view.setPenTool(if (it) RemoteView.PenTool.DRAW else RemoteView.PenTool.OFF) },
                    colors = toggleColors,
                    modifier = Modifier.size(48.dp),
                ) { Icon(Icons.Outlined.Brush, stringResource(R.string.pen_tool)) }
                IconButton(onClick = { palette = true }, enabled = pen.ready, modifier = Modifier.size(48.dp)) {
                    Swatch(pen.color, stringResource(R.string.pen_color_value, hexColor(pen.color)))
                }
                IconToggleButton(
                    checked = pen.tool == RemoteView.PenTool.PICK,
                    enabled = pen.ready,
                    onCheckedChange = { view.setPenTool(if (it) RemoteView.PenTool.PICK else RemoteView.PenTool.DRAW) },
                    colors = toggleColors,
                    modifier = Modifier.size(48.dp),
                ) { Icon(Icons.Outlined.Colorize, stringResource(R.string.pen_pick)) }
                IconButton(onClick = view::undoPen, enabled = pen.ready && pen.canUndo, modifier = Modifier.size(48.dp)) {
                    Icon(Icons.AutoMirrored.Outlined.Undo, stringResource(R.string.pen_undo))
                }
                IconButton(onClick = view::clearPen, enabled = pen.ready && pen.canClear, modifier = Modifier.size(48.dp)) {
                    Icon(Icons.Outlined.DeleteOutline, stringResource(R.string.pen_clear))
                }
            }
        }
    }
    if (palette) {
        PenColorDialog(
            initial = pen.color,
            onDismiss = { palette = false },
            onApply = {
                view.setPenColor(it)
                view.setPenTool(RemoteView.PenTool.DRAW)
                palette = false
            },
        )
    }
}

private val penColors = listOf(DEFAULT_PEN_COLOR, 0xff5252, 0xff9d35, 0x36cf77, 0x42b7ff, 0xba8cff, 0xffffff, 0x171717)

@Composable
private fun PenColorDialog(initial: Int, onDismiss: () -> Unit, onApply: (Int) -> Unit) {
    var color by remember { mutableStateOf(initial) }
    var hex by remember { mutableStateOf(hexColor(initial)) }
    val parsed = parseHexColor(hex)
    val select = { rgb: Int ->
        color = rgb
        hex = hexColor(rgb)
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.pen_color)) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                for (row in penColors.chunked(4)) {
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceEvenly) {
                        for (preset in row) {
                            IconToggleButton(
                                checked = parsed == preset,
                                onCheckedChange = { select(preset) },
                                modifier = Modifier.size(48.dp),
                            ) { Swatch(preset, hexColor(preset), selected = parsed == preset) }
                        }
                    }
                }
                OutlinedTextField(
                    value = hex,
                    onValueChange = { input ->
                        hex = input
                        parseHexColor(input)?.let { color = it }
                    },
                    label = { Text(stringResource(R.string.pen_hex)) },
                    isError = parsed == null,
                    singleLine = true,
                    leadingIcon = { Swatch(color) },
                    modifier = Modifier.fillMaxWidth(),
                )
                val channels = listOf(R.string.pen_red to 16, R.string.pen_green to 8, R.string.pen_blue to 0)
                for ((label, shift) in channels) {
                    val value = color shr shift and 0xff
                    Text(stringResource(label, value), style = MaterialTheme.typography.labelMedium)
                    Slider(
                        value = value.toFloat(),
                        valueRange = 0f..255f,
                        onValueChange = {
                            val keep = color and (0xff shl shift).inv()
                            select(keep or (it.roundToInt() shl shift))
                        },
                    )
                }
            }
        },
        confirmButton = {
            TextButton(onClick = { parsed?.let(onApply) }, enabled = parsed != null) {
                Text(stringResource(R.string.pen_apply))
            }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.close)) } },
    )
}

@Composable
private fun Swatch(rgb: Int, description: String? = null, selected: Boolean = false) {
    val outline = if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outline
    Surface(
        shape = CircleShape,
        color = Color.Transparent,
        modifier = Modifier.size(28.dp).border(if (selected) 3.dp else 1.dp, outline, CircleShape),
    ) {
        Box(
            Modifier
                .padding(if (selected) 5.dp else 2.dp)
                .clip(CircleShape)
                .background(Color(rgb or 0xff000000.toInt()))
                .then(if (description != null) Modifier.semantics { contentDescription = description } else Modifier),
        )
    }
}

private fun hexColor(rgb: Int) = String.format(Locale.ROOT, "#%06X", rgb)
private fun parseHexColor(value: String) =
    value.trim().removePrefix("#").takeIf { it.matches(Regex("[0-9a-fA-F]{6}")) }?.toIntOrNull(16)
