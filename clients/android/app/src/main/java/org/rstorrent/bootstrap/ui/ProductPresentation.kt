package org.rstorrent.bootstrap.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import org.rstorrent.bootstrap.ProductEngineService
import org.rstorrent.bootstrap.ProductSlice
import org.rstorrent.bootstrap.ProductUiModel

/**
 * Follows a slice of the product state. The first value is read during
 * composition, so a screen is complete in its first frame; later values are
 * derived off the main thread and arrive only when the slice changes.
 */
@Composable
internal fun <T> ProductSlice<T>.collect(): State<T> =
    // A different slice starts from its own value, never the previous slice's.
    key(this) {
        val initial = remember { current }
        updates.collectAsStateWithLifecycle(initialValue = initial)
    }

private class LeaseHolder {
    var service: ProductEngineService? = null
    var presented: Any? = null
}

/**
 * Leases what a screen presents for as long as the screen is started
 * (Tactical 406). [present] runs once when the lease begins and again only
 * when [request] changes; [release] runs once when the screen stops or
 * leaves, on the service that was leased. The lease is taken again when the
 * activity returns, when it binds another service, and when a data reset
 * replaces the presentation repository.
 */
@Composable
internal fun <R> PresentationLease(
    model: ProductUiModel,
    request: R,
    present: (ProductEngineService, R) -> Unit,
    release: (ProductEngineService) -> Unit,
) {
    val owner by model.service.collectAsState()
    val generation by model.presentationGeneration.collect()
    val holder = remember { LeaseHolder() }
    val currentRequest by rememberUpdatedState(request)
    val currentPresent by rememberUpdatedState(present)
    val currentRelease by rememberUpdatedState(release)
    LifecycleStartEffect(owner, generation) {
        // Read at start: the service is unbound while the activity is stopped.
        var leased = model.service.value
        val starting = currentRequest
        holder.service = leased
        holder.presented = starting
        leased?.let { currentPresent(it, starting) }
        onStopOrDispose {
            // Stopping and then leaving reaches here twice.
            leased?.let { currentRelease(it) }
            leased = null
            holder.service = null
        }
    }
    LaunchedEffect(request) {
        val leased = holder.service ?: return@LaunchedEffect
        // The start above already presented the request it began with.
        if (holder.presented != request) {
            holder.presented = request
            currentPresent(leased, request)
        }
    }
}
