package io.github.second_reality.ps5wakeup

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedCard
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp

/** Colors chosen by the user in the system, if it supports it. */
@Composable
fun AppTheme(content: @Composable () -> Unit) {
    val dark = isSystemInDarkTheme()
    val context = LocalContext.current
    val colors = when {
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.S ->
            if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
        dark -> darkColorScheme()
        else -> lightColorScheme()
    }
    MaterialTheme(colorScheme = colors, content = content)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MainScreen(state: State) {
    var showLog by rememberSaveable { mutableStateOf(false) }
    val requestNotifications = rememberNotificationRequest()
    Scaffold(
        topBar = {
            CenterAlignedTopAppBar(title = { Text(stringResource(R.string.title)) })
        },
    ) { padding ->
        Column(Modifier.padding(padding).imePadding().fillMaxSize()) {
            AddAddress(state.configError, Modifier.padding(horizontal = 16.dp))
            // Its box is aligned with the address: it has a padding of 8 dp.
            ShowLogCheckbox(showLog, Modifier.padding(start = 8.dp)) { showLog = it }
            LazyColumn(
                // Not higher than the list, so that the messages follow it.
                modifier = Modifier.weight(1f, fill = false),
                contentPadding = PaddingValues(16.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                item { SearchState(state) }
                items(state.consoles, key = { "console ${it.key}" }) {
                    ConsoleCard(it) {
                        Native.wake(it.key)
                        requestNotifications()
                    }
                }
                items(state.addresses, key = { "address ${it.ip}" }) { AddressCard(it) }
            }
            if (showLog) Messages(state.messages, Modifier.weight(1f))
        }
    }
}

@Composable
private fun ShowLogCheckbox(checked: Boolean, modifier: Modifier, onChange: (Boolean) -> Unit) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        modifier = modifier.toggleable(checked, role = Role.Checkbox, onValueChange = onChange)
            .padding(end = 16.dp),
    ) {
        Checkbox(checked, onCheckedChange = null, Modifier.padding(8.dp))
        Text("Show log")
    }
}

/** Field to add the address of a console. */
@Composable
private fun AddAddress(configError: String?, modifier: Modifier) {
    var address by rememberSaveable { mutableStateOf("") }
    var error by rememberSaveable { mutableStateOf("") }
    fun add() {
        error = Native.add(address)
        if (error.isEmpty()) address = ""
    }
    Column(modifier) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedTextField(
                value = address,
                // Number keyboards have a comma instead of a point in some languages.
                onValueChange = { address = it.replace(',', '.') },
                label = { Text("IP address of a console") },
                isError = error.isNotEmpty(),
                singleLine = true,
                keyboardOptions = KeyboardOptions(
                    keyboardType = KeyboardType.Decimal,
                    imeAction = ImeAction.Done,
                ),
                keyboardActions = KeyboardActions(onDone = {
                    add()
                    // Keep the keyboard to fix a mistake.
                    if (error.isEmpty()) defaultKeyboardAction(ImeAction.Done)
                }),
                modifier = Modifier.weight(1f),
            )
            FilledTonalButton(onClick = ::add) { Text("Add") }
        }
        if (error.isNotEmpty()) ErrorText(error)
        if (configError != null) ErrorText(configError)
    }
}

/** What to tell about the search itself. */
@Composable
private fun SearchState(state: State) {
    val empty = state.consoles.isEmpty() && state.addresses.isEmpty()
    when {
        state.searchError != null -> ErrorText("Search failed: ${state.searchError}")
        empty && !state.searched -> Progress("Looking for PS5 consoles...")
        empty -> Text("No PS5 console found on the network.")
    }
}

/**
 * Return a function which asks to allow notifications, if needed: one is shown
 * during a wake-up. Android ignores it once the user refused twice.
 */
@Composable
private fun rememberNotificationRequest(): () -> Unit {
    val context = LocalContext.current
    // Whatever the answer is, the wake-up goes on.
    val launcher = rememberLauncherForActivityResult(RequestPermission()) { allowed ->
        if (allowed) WakeService.showNotification(context)
    }
    return {
        // Always allowed before Android 13.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            launcher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }
}

@Composable
private fun ConsoleCard(console: Console, onWake: () -> Unit) {
    OutlinedCard(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(16.dp), Arrangement.spacedBy(8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text(console.name, style = MaterialTheme.typography.titleMedium)
                    Text(console.status, color = statusColor(console))
                    Secondary(console.ip)
                }
                if (console.manual) {
                    TextButton(
                        onClick = { Native.remove(console.ip) },
                        enabled = console.canRemove,
                    ) { Text("Remove") }
                }
                Button(onClick = onWake, enabled = console.canWake) {
                    Text("Wake up")
                }
            }
            if (console.step != null) Progress(console.step)
            if (console.error != null) ErrorText(console.error)
            if (console.help != null) Text(console.help)
        }
    }
}

/** An address added by the user, where no console was found yet. */
@Composable
private fun AddressCard(address: Address) {
    OutlinedCard(Modifier.fillMaxWidth()) {
        Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(address.ip, style = MaterialTheme.typography.titleMedium)
                Secondary(if (address.asked) "No answer" else "Contacting...")
            }
            TextButton(onClick = { Native.remove(address.ip) }) { Text("Remove") }
        }
    }
}

/** Details of what is going on. The text can be selected and copied. */
@Composable
private fun Messages(messages: String, modifier: Modifier) {
    val scroll = rememberScrollState()
    // Saved like the position, to compare them after a rotation.
    var end by rememberSaveable { mutableIntStateOf(0) }
    // Follow the last message, unless the user scrolled up from the end.
    LaunchedEffect(scroll.maxValue) {
        // Not known before the text is first shown.
        if (scroll.maxValue == Int.MAX_VALUE) return@LaunchedEffect
        if (scroll.value >= minOf(end, scroll.maxValue)) scroll.scrollTo(scroll.maxValue)
        end = scroll.maxValue
    }
    SelectionContainer(modifier.fillMaxWidth().verticalScroll(scroll).padding(16.dp)) {
        Text(
            messages,
            style = MaterialTheme.typography.bodySmall,
            fontFamily = FontFamily.Monospace,
        )
    }
}

@Composable
private fun Progress(text: String) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
        Text(text)
    }
}

@Composable
private fun ErrorText(text: String) = Text(text, color = MaterialTheme.colorScheme.error)

@Composable
private fun Secondary(text: String) = Text(
    text,
    color = MaterialTheme.colorScheme.onSurfaceVariant,
    style = MaterialTheme.typography.bodyMedium,
)

@Composable
private fun statusColor(console: Console): Color = when {
    console.on -> Color(0xFF2EA043)
    console.restMode -> Color(0xFFD67E18)
    else -> MaterialTheme.colorScheme.onSurfaceVariant
}
