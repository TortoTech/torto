package org.tortotech.torto

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** One visual and accessibility implementation for reader and settings controls. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable internal fun ReadingCapsuleSlider(
    value:Float,enabled:Boolean,label:String,range:ClosedFloatingPointRange<Float>,steps:Int=0,
    thumbText:String?=null,marker:Float?=null,onChange:(Float)->Unit,onCommit:(Float)->Unit,
    leading:@Composable ()->Unit,trailing:(@Composable ()->Unit)?=null,
){
    var pending by remember(value){mutableFloatStateOf(value)}
    val dark = MaterialTheme.colorScheme.background.luminance() < .5f
    val track = if(dark) MaterialTheme.colorScheme.surfaceContainerHigh else Color(0xffeceeee)
    val selected = if(dark) Color(0xff414449) else Color(0xffe0e2e5)
    val dot = if(dark) Color(0xff666a73) else Color(0xffb7c0cc)
    val thumb = if(dark) Color(0xffa5a5a8) else Color.White
    val thumbSize = 32.dp
    val trackHeight = 36.dp
    val inset = (trackHeight - thumbSize) / 2
    fun fraction(v:Float) = ((v - range.start) / (range.endInclusive - range.start)).coerceIn(0f, 1f)
    BoxWithConstraints(
        Modifier.fillMaxWidth().height(48.dp).drawBehind {
            val diameter = trackHeight.toPx()
            val span = (size.width - diameter).coerceAtLeast(0f)
            val radius = diameter / 2f
            val top = center.y - radius
            val width = diameter + span * fraction(value)
            val rtl = layoutDirection == LayoutDirection.Rtl
            drawRoundRect(track, Offset(0f, top), Size(size.width, diameter), CornerRadius(radius))
            drawRoundRect(selected, Offset(if(rtl) size.width - width else 0f, top), Size(width, diameter), CornerRadius(radius))
            if(marker != null && value != marker) {
                val x = radius + span * fraction(marker)
                drawCircle(dot, 3.dp.toPx(), Offset(if(rtl) size.width - x else x, center.y))
            }
        },
        contentAlignment=Alignment.Center
    ){
        Slider(value,{pending=it;onChange(it)},Modifier.fillMaxSize().padding(horizontal=inset).semantics {
            contentDescription=label
            thumbText?.let {stateDescription=it}
        },enabled=enabled,valueRange=range,steps=steps,onValueChangeFinished={onCommit(pending)},
            thumb={
                Box(Modifier.size(thumbSize).shadow(3.dp,CircleShape).background(thumb,CircleShape),contentAlignment=Alignment.Center){
                    thumbText?.let {Text(it,fontSize=14.sp,lineHeight=18.sp,fontWeight=FontWeight.Medium,color=Color(0xff252a32))}
                }
            },track={Spacer(Modifier.fillMaxWidth().height(trackHeight))})
        // Endpoint buttons overlay the track but never own the thumb's touch area.
        val span = (maxWidth - trackHeight).coerceAtLeast(0.dp)
        val position = span * fraction(value)
        val left = position + inset
        val right = span - position + inset
        if(left >= (if(trailing == null) 28.dp else 18.dp)) {
            Box(Modifier.align(Alignment.CenterStart).width(minOf(left, trackHeight)).fillMaxHeight(),
                contentAlignment=Alignment.Center){leading()}
        }
        if(trailing != null && right >= 18.dp) {
            Box(Modifier.align(Alignment.CenterEnd).width(minOf(right, trackHeight)).fillMaxHeight(),
                contentAlignment=Alignment.Center){trailing()}
        }
    }
}
