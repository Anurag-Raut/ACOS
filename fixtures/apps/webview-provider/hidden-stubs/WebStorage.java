package android.webkit;

public class WebStorage {
    public interface QuotaUpdater { void updateQuota(long newQuota); }
    public WebStorage() {}
    public void getOrigins(ValueCallback<java.util.Map> callback) {}
    public void getUsageForOrigin(String origin, ValueCallback<Long> callback) {}
    public void getQuotaForOrigin(String origin, ValueCallback<Long> callback) {}
    public void setQuotaForOrigin(String origin, long quota) {}
    public void deleteOrigin(String origin) {}
    public void deleteAllData() {}
}
