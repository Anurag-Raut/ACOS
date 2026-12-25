package android.webkit;

public class GeolocationPermissions {
    public interface Callback { void invoke(String origin, boolean allow, boolean retain); }
    public GeolocationPermissions() {}
    public void getOrigins(ValueCallback<java.util.Set<String>> callback) {}
    public void getAllowed(String origin, ValueCallback<Boolean> callback) {}
    public void clear(String origin) {}
    public void allow(String origin) {}
    public void clearAll() {}
}
