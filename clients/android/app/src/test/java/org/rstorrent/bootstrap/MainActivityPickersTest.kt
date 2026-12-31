package org.rstorrent.bootstrap

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class MainActivityPickersTest {
    @Test
    fun aMultipleSelectionKeepsItsOrderWithoutRepeats() {
        assertEquals(
            listOf("content://b", "content://a"),
            pickedDocuments(
                clipItems = listOf("content://b", null, "content://a", "content://b"),
                single = "content://first",
            ),
        )
    }

    @Test
    fun aSingleSelectionComesFromTheResultData() {
        assertEquals(
            listOf("content://only"),
            pickedDocuments(clipItems = emptyList(), single = "content://only"),
        )
        assertTrue(pickedDocuments<String>(clipItems = emptyList(), single = null).isEmpty())
    }

    @Test
    fun clipDataWithoutDocumentsDoesNotFallBackToTheResultData() {
        assertTrue(
            pickedDocuments(clipItems = listOf(null), single = "content://only").isEmpty(),
        )
    }

    @Test
    fun aPickerThatFailsToOpenReleasesItsLease() {
        val changes = mutableListOf<Boolean>()
        ProductInteractionRegistry.resetForTest()
        ProductInteractionRegistry.attach { changes += LEASE in it }
        try {
            changes.clear()
            withInteractionLease(LEASE) {}
            assertEquals(listOf(true), changes)
            releaseLease(LEASE)

            changes.clear()
            assertThrows(IllegalStateException::class.java) {
                withInteractionLease(LEASE) { error("no picker") }
            }
            assertEquals(listOf(true, false), changes)
        } finally {
            ProductInteractionRegistry.resetForTest()
        }
    }

    private companion object {
        const val LEASE = "picker_test"
    }
}
