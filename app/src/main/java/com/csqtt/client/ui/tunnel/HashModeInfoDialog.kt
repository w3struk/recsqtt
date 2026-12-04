package com.csqtt.client.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.csqtt.client.CsqttConstants
import com.csqtt.client.ui.design.CsqttShapes
import com.csqtt.client.ui.design.CsqttSizes

@Composable
internal fun HashModeInfoDialog(mode: String? = null, onDismiss: () -> Unit) {
    val (title, text) = when (mode) {
        CsqttConstants.VkAutoHash.MODE_AUTO_API -> "Режим «Авто API»" to """
            • Приложение создаёт необходимые звонки через официальный метод VK API calls.start.
            • Количество хешей выбирается автоматически — от 1 до 6 по числу потоков.
            • Звонки живут дольше процесса: обычная остановка их не закрывает, они переиспользуются на следующем подключении. calls.forceFinish — только явная команда «Закрыть звонки VK», инвалидация токена или истечение TTL.
            • VK access token хранится в защищённом Android Keystore.
        """.trimIndent()
        CsqttConstants.VkAutoHash.MODE_AUTO_JS -> "Режим «Авто ВК»" to """
            • Rust повторяет браузерную цепочку VK Calls: получает call-token через messages.getCallToken, открывает сессию OK Calls и создаёт один звонок через vchat.startConversation.
            • session_key и идентификаторы звонков остаются внутри Rust-процесса и не выводятся в журнал.
            • Это единственный автоматический запасной режим: отдельных режимов кредов «Капча» и «Авто» больше нет.
            • Создатель удерживает звонок до отключения туннеля.
            • WSS и WebTransport не запускаются, поскольку для получения join_link и TURN-хешей они не требуются.
        """.trimIndent()
        else -> "Режимы ВК Хешей" to """
            • Авто API — создаёт звонки официальным методом calls.start по вашему VK-токену и переиспользует их между запусками: обычная остановка звонки не закрывает. Завершаются только явной командой «Закрыть звонки VK», при инвалидации токена или по TTL.

            • Авто ВК — браузерная цепочка VK Calls: messages.getCallToken → vchat.startConversation, один звонок на сессию; TURN — vchat.getConversationParams. Требует ваш VK-токен. При отключении звонок завершается.
        """.trimIndent()
    }

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Surface(
            shape = CsqttShapes.Dialog,
            color = appSectionCardColor(),
            contentColor = MaterialTheme.colorScheme.onSurface,
            border = BorderStroke(1.dp, appSectionCardBorderColor()),
            tonalElevation = 0.dp,
            modifier = Modifier.fillMaxWidth(0.92f),
        ) {
            Column(
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(title, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
                Text(
                    text = text,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    lineHeight = 16.sp,
                )
                Button(
                    onClick = onDismiss,
                    modifier = Modifier.fillMaxWidth().height(CsqttSizes.ControlHeight),
                    shape = CsqttShapes.Pill,
                    colors = ButtonDefaults.buttonColors(contentColor = MaterialTheme.colorScheme.onPrimary),
                ) {
                    Text("Понятно", style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold)
                }
            }
        }
    }
}
