package org.tortotech.torto

import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.tortotech.torto.core.*

@Composable fun SettingsRow(icon:String,title:String,subtitle:String?=null,onClick:()->Unit) {
    SettingsItem(title,description=subtitle,icon=icon,onClick=onClick)
}
@Composable fun SectionLabel(text:String) {Text(text,Modifier.padding(start=16.dp,top=4.dp),color=MaterialTheme.colorScheme.onSurfaceVariant,fontSize=13.sp)}
@Composable fun durationLabel(ms: ULong): String {
    val minutes = (ms / 60000uL).toLong()
    return when {
        ms > 0uL && minutes == 0L -> tr("不到 1 分钟", "<1 min")
        minutes < 60 -> tr("{n} 分钟", "{n} min", "$minutes")
        else -> tr("{n} 小时 {n} 分钟", "{n} h {n} min", "${minutes / 60}", "${minutes % 60}")
    }
}

@Composable fun ProfileScreen(state:ScreenState,onStatistics:()->Unit) {
    LazyColumn(contentPadding=PaddingValues(vertical=12.dp)) {
        item { Card(onClick=onStatistics,modifier=Modifier.padding(start=16.dp,end=16.dp,top=4.dp,bottom=12.dp),colors=CardDefaults.cardColors(containerColor=MaterialTheme.colorScheme.surface)) {
            Row(Modifier.fillMaxWidth().padding(20.dp),verticalAlignment=Alignment.CenterVertically){Column(Modifier.weight(1f)) {
                Text(tr("阅读统计","Reading statistics"),style=MaterialTheme.typography.titleMedium)
                Spacer(Modifier.height(12.dp));Text(state.statistics?.let { durationLabel(it.today) } ?: "—",style=MaterialTheme.typography.headlineMedium)
                Text(tr("今日阅读","Today"));Spacer(Modifier.height(8.dp))
                Text(tr("本周","This week")+" ${state.statistics?.let { durationLabel(it.week) } ?: "—"} · ${state.statistics?.days ?: 0u} "+readingUnit(true, (state.statistics?.days ?: 0u).toULong()),style=MaterialTheme.typography.bodyMedium)
            };AppIcon("next",size=IconSizes.Chevron)}
        } }
    }
}
@Composable fun SettingsScreen(state:ScreenState,open:(String)->Unit) {
    LazyColumn(contentPadding=PaddingValues(start=16.dp,end=16.dp,top=8.dp,bottom=16.dp),verticalArrangement=Arrangement.spacedBy(12.dp)) {
        item { SettingsGroup {
            InterfaceSettingsRows(state,open)
            SettingsRow("type",tr("AI 排版","AI layout")){open("layout")}
            SettingsRow("gesture",tr("快捷手势","Gesture shortcuts")){open("gestures")}
        } }
        item { SettingsGroup {
            SettingsRow("ai",tr("AI 提供商","AI providers")){open("ai")}
            SettingsRow("translate",tr("翻译","Translation")){open("translation")}
            SettingsRow("chat",tr("阅读助手","Reading assistant")){open("assistant")}
        } }
        item { SettingsGroup {
            SettingsRow("cloud",tr("云同步","Cloud sync")){open("sync")}
            SettingsRow("info",tr("关于","About")){open("about")}
        } }
    }
}
