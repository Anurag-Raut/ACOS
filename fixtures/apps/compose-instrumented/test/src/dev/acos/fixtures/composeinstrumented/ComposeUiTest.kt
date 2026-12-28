package dev.acos.fixtures.composeinstrumented

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class ComposeUiTest {
    @get:Rule
    val compose = createAndroidComposeRule<ComposeActivity>()

    @Test
    fun composeSemanticsAndClick() {
        compose.onNodeWithText("Hello Compose").assertIsDisplayed()
        compose.onNodeWithText("Clicks: 0").assertIsDisplayed()
        compose.onNodeWithContentDescription("Increment").performClick()
        compose.onNodeWithText("Clicks: 1").assertIsDisplayed()
    }

    @Test
    fun composeTagFindsTheTitle() {
        compose.onNodeWithTag("title").assertTextEquals("Hello Compose")
    }
}
