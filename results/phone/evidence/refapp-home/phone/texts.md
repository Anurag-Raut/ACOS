# refapp-home — phone visible text dumps

## step 0 launch [pass]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
labels: ["RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "See a word you don't know", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 1 tap [pass]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
target: {"text": "", "content_desc": "Set up RefApp", "identifier": "", "enabled": true, "checked": null, "clickable": null, "bounds": null}
labels: ["RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "Open RefApp", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 2 tap [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
labels: ["Circle it", "RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 3 tap [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
labels: ["Circle it", "RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 4 tap [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
labels: ["Add to Anki", "RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "See what it means", "Set up RefApp", "understanding, consent", "がいった。", "がてん", "なるほど、", "合点"]

## step 5 wait_for [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
labels: ["Add to Anki", "RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "See what it means", "Set up RefApp", "understanding, consent", "がいった。", "がてん", "なるほど、", "合点"]

## step 6 capture [pass]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
labels: ["Add it to Anki", "RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "Set up RefApp", "understanding, consent", "✓ Added", "がいった。", "がてん", "なるほど、", "合点"]

## step 7 assert_text [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
assertion: {"kind": "text", "expected": "Daily streak", "mode": "contains", "passed": false, "expected_bounds": null}
labels: ["+1", "Add it to Anki", "RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 8 assert_text [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
assertion: {"kind": "text", "expected": "Recently looked up", "mode": "contains", "passed": false, "expected_bounds": null}
labels: ["RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "See a word you don't know", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 9 assert_text [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
assertion: {"kind": "text", "expected": "Anki", "mode": "exact", "passed": false, "expected_bounds": null}
labels: ["RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "See a word you don't know", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 10 tap [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
labels: ["RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "Open RefApp", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 11 wait_for [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
labels: ["Circle it", "RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 12 capture [pass]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
labels: ["Circle it", "RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "Set up RefApp", "がいった。", "なるほど、", "合点"]

## step 13 assert_text [fail]
screen: {"activity": "com.refapp/com.refapp.app.MainActivity", "package": "com.refapp", "app_bundle_in_snapshot": "com.refapp"}
assertion: {"kind": "text", "expected": "Study activity", "mode": "contains", "passed": false, "expected_bounds": null}
labels: ["RefApp looks up words you circle on screen and saves them to Anki.", "Look up Japanese in any app, then study it.", "See what it means", "Set up RefApp", "がいった。", "なるほど、", "合点"]
