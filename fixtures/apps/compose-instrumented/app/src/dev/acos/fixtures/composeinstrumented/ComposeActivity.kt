package dev.acos.fixtures.composeinstrumented

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp

class ComposeActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            var clicks by remember { mutableStateOf(0) }
            Column(Modifier.padding(16.dp)) {
                BasicText("Hello Compose", Modifier.testTag("title"))
                BasicText("Clicks: $clicks", Modifier.testTag("count"))
                Box(
                    Modifier
                        .size(180.dp, 56.dp)
                        .background(Color(0xFF1E5AA8))
                        .clickable { clicks += 1 }
                        .semantics {
                            contentDescription = "Increment"
                            role = Role.Button
                        }
                ) {
                    BasicText("Tap me")
                }
            }
        }
    }
}
