@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package org.rstorrent.bootstrap.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import org.rstorrent.bootstrap.R
import org.rstorrent.bootstrap.ProductUiModel
import org.rstorrent.session.uniffi.DiagnosticCategory
import org.rstorrent.session.uniffi.DiagnosticProfile
import org.rstorrent.session.uniffi.DiagnosticSeverity

/** The diagnostic filter the Logs screen leases. */
private val LOG_CATEGORIES =
    listOf(
        "",
        "lifecycle",
        "discovery",
        "tracker",
        "peer",
        "metadata",
        "scheduler",
        "piece",
        "storage",
        "integrity",
        "platform",
        "performance",
    )

private data class LogsRequest(
    val profile: DiagnosticProfile,
    val severity: DiagnosticSeverity,
    val category: String,
    val torrentOnly: Boolean,
    val selectedTorrent: String?,
)

@Composable
internal fun LogsShell(
    model: ProductUiModel,
    onBack: () -> Unit,
) {
    val logs by model.logs.collect()
    val events = logs.events
    val selectedTorrent = logs.selectedTorrent
    var profileName by rememberSaveable { mutableStateOf(DiagnosticProfile.NORMAL.name) }
    var severityName by rememberSaveable { mutableStateOf(DiagnosticSeverity.INFO.name) }
    var category by rememberSaveable { mutableStateOf("") }
    var torrentOnly by rememberSaveable { mutableStateOf(false) }
    var profileMenu by remember { mutableStateOf(false) }
    var severityMenu by remember { mutableStateOf(false) }
    var categoryMenu by remember { mutableStateOf(false) }
    // Diagnostics are delivered only while this screen is started: a release
    // build leases them for the open Logs screen and stops when it closes or
    // the app goes to the background.
    PresentationLease(
        model = model,
        request =
            LogsRequest(
                DiagnosticProfile.valueOf(profileName),
                DiagnosticSeverity.valueOf(severityName),
                category,
                torrentOnly && selectedTorrent != null,
                selectedTorrent,
            ),
        present = { service, request ->
            service.configureDiagnostics(
                request.profile,
                request.severity,
                request.category.takeIf(String::isNotEmpty)?.let { listOf(DiagnosticCategory(it)) }.orEmpty(),
                request.torrentOnly,
            )
            service.setDiagnosticsActive(true)
        },
        release = { it.setDiagnosticsActive(false) },
    )
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.logs_title)) },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(
                            Icons.AutoMirrored.Outlined.ArrowBack,
                            contentDescription = stringResource(R.string.action_back),
                        )
                    }
                },
            )
        },
    ) { padding ->
        // Only the rows on screen are composed; the controls scroll with them.
        LazyColumn(Modifier.fillMaxSize().padding(padding)) {
            item("filters", contentType = "controls") {
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 8.dp),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Box {
                        TextButton(onClick = { profileMenu = true }) {
                            Text(stringResource(R.string.logs_profile, profileName.lowercase()))
                        }
                        DropdownMenu(profileMenu, onDismissRequest = { profileMenu = false }) {
                            DiagnosticProfile.entries.forEach { profile ->
                                DropdownMenuItem(
                                    text = { Text(profile.name.lowercase()) },
                                    onClick = { profileName = profile.name; profileMenu = false },
                                )
                            }
                        }
                    }
                    Box {
                        TextButton(onClick = { severityMenu = true }) {
                            Text(stringResource(R.string.logs_minimum, severityName.lowercase()))
                        }
                        DropdownMenu(severityMenu, onDismissRequest = { severityMenu = false }) {
                            DiagnosticSeverity.entries.forEach { severity ->
                                DropdownMenuItem(
                                    text = { Text(severity.name.lowercase()) },
                                    onClick = { severityName = severity.name; severityMenu = false },
                                )
                            }
                        }
                    }
                }
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(Modifier.weight(1f)) {
                        TextButton(onClick = { categoryMenu = true }) {
                            Text(
                                stringResource(
                                    R.string.logs_category,
                                    category.ifEmpty { stringResource(R.string.logs_all) },
                                ),
                            )
                        }
                        DropdownMenu(categoryMenu, onDismissRequest = { categoryMenu = false }) {
                            LOG_CATEGORIES.forEach { option ->
                                DropdownMenuItem(
                                    text = {
                                        Text(option.ifEmpty { stringResource(R.string.logs_all) })
                                    },
                                    onClick = { category = option; categoryMenu = false },
                                )
                            }
                        }
                    }
                    Text(stringResource(R.string.logs_current_torrent))
                    Switch(
                        checked = torrentOnly && selectedTorrent != null,
                        onCheckedChange = { torrentOnly = it },
                        enabled = selectedTorrent != null,
                    )
                }
                HorizontalDivider()
            }
            item("delivery-health", contentType = "health") {
                ListItem(
                    headlineContent = { Text(stringResource(R.string.logs_delivery_health)) },
                    supportingContent = {
                        Text(
                            stringResource(
                                R.string.logs_delivery_summary,
                                logs.sourceEvicted,
                                logs.localEvicted.toLong(),
                                logs.resets.toLong(),
                            ),
                        )
                    },
                )
                HorizontalDivider()
            }
            if (events.isEmpty()) {
                item("empty", contentType = "empty") {
                    Text(
                        stringResource(R.string.logs_empty),
                        modifier = Modifier.padding(24.dp),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            // Newest first: the latest event is visible without scrolling.
            items(events, key = { it.sequence }, contentType = { "log" }) { event ->
                ListItem(
                    headlineContent = { Text(event.code, fontFamily = FontFamily.Monospace) },
                    supportingContent = {
                        Column {
                            Text(
                                "${event.severity.name.lowercase()} · ${event.category.value}",
                                fontFamily = FontFamily.Monospace,
                            )
                            Text(event.message)
                        }
                    },
                )
                HorizontalDivider()
            }
        }
    }
}
