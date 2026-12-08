package dev.acos.fixtures.a11ybubble;

/**
 * The same service declared without {@code canRetrieveWindowContent}: its
 * window reads answer the AOSP refusal, so it never logs another app's text.
 */
public class NoCapService extends BubbleService {
}
