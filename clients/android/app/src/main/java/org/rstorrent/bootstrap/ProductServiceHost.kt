package org.rstorrent.bootstrap

import android.content.Context
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.flow.MutableStateFlow
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.ResponseEnvelope

internal class ProductDataResetInProgressException :
    IllegalStateException("clear data is already in progress")

/**
 * What [ProductEngineService] lends its domain controllers. The service stays
 * the only owner of the scope, the published state, the application client and
 * the command mutex; a controller owns the jobs and mutexes of its own domain.
 */
internal interface ProductServiceHost {
    /** The service itself: a localized context that may start activities. */
    val context: Context
    val scope: CoroutineScope
    val mutableState: MutableStateFlow<ProductState>

    /** The open client. A data reset replaces it, so read it for each use. */
    val client: AndroidApplicationClient
    val clientOpen: Boolean
    val clientReady: Deferred<Unit>
    val stopped: Boolean
    val dataResetActive: Boolean
    val notifications: AndroidNotificationCoordinator
    val lifecycle: ProductLifecycleCoordinator
    val interactionLeaseCount: Int

    /** Reports and returns true when a data reset forbids other mutations. */
    fun rejectMutationDuringDataReset(): Boolean

    fun reportError(error: Throwable)

    fun nextRequestId(): String

    /** The default download folder, when it can take a new torrent. */
    fun currentSafRootForAdd(): String?

    /** Dispatches once the client is ready and reports any failure. */
    fun dispatch(command: Command)

    suspend fun dispatchAwait(command: Command)

    /**
     * Dispatches [command] and fails on an engine error. Only the data reset
     * may pass [dataResetOwner], which bypasses the fence it raised.
     */
    suspend fun dispatchForResponse(
        command: Command,
        expectedRevision: String? = null,
        dataResetOwner: Boolean = false,
    ): ResponseEnvelope

    /** Runs a client mutation under the command mutex and data reset fence. */
    suspend fun <T> withProductCommand(mutation: suspend () -> T): T

    /** Waits until every command admitted before a data reset has finished. */
    suspend fun awaitProductCommands()
}
