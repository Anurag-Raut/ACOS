package dev.acos.fixtures.testlab;

import static androidx.test.espresso.Espresso.onView;
import static androidx.test.espresso.action.ViewActions.click;
import static androidx.test.espresso.action.ViewActions.closeSoftKeyboard;
import static androidx.test.espresso.action.ViewActions.scrollTo;
import static androidx.test.espresso.action.ViewActions.typeText;
import static androidx.test.espresso.assertion.ViewAssertions.matches;
import static androidx.test.espresso.matcher.ViewMatchers.isDisplayed;
import static androidx.test.espresso.matcher.ViewMatchers.withId;
import static androidx.test.espresso.matcher.ViewMatchers.withText;
import static org.junit.Assert.assertEquals;

import androidx.lifecycle.Lifecycle;
import androidx.test.core.app.ActivityScenario;
import androidx.test.ext.junit.rules.ActivityScenarioRule;
import androidx.test.ext.junit.runners.AndroidJUnit4;
import org.junit.Rule;
import org.junit.Test;
import org.junit.runner.RunWith;

/** Espresso: launch, click, type, close the keyboard, scroll. */
@RunWith(AndroidJUnit4.class)
public final class MainActivityTest {
    @Rule
    public final ActivityScenarioRule<MainActivity> rule =
            new ActivityScenarioRule<>(MainActivity.class);

    @Test
    public void clickShowsTheGreeting() {
        onView(withId(R.id.greet)).perform(click());
        onView(withId(R.id.result)).check(matches(withText("Hello, nobody")));
    }

    @Test
    public void typedNameIsGreeted() {
        onView(withId(R.id.name)).perform(typeText("Ada"), closeSoftKeyboard());
        onView(withId(R.id.greet)).perform(click());
        onView(withId(R.id.result)).check(matches(withText("Hello, Ada")));
    }

    @Test
    public void scrollReachesTheLastButton() {
        onView(withId(R.id.finish)).perform(scrollTo(), click());
        onView(withId(R.id.result)).check(matches(withText("Finished")));
    }

    @Test
    public void scenarioMovesThroughTheLifecycle() {
        ActivityScenario<MainActivity> scenario = rule.getScenario();
        assertEquals(Lifecycle.State.RESUMED, scenario.getState());
        scenario.recreate();
        onView(withId(R.id.greet)).check(matches(isDisplayed()));
    }
}
