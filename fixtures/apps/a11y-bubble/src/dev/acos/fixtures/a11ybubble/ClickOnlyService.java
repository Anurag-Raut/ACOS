package dev.acos.fixtures.a11ybubble;

/**
 * The same service subscribed to {@code typeViewClicked} only: a window-state
 * event is not wanted by it, so it must never be delivered.
 */
public class ClickOnlyService extends BubbleService {
}
