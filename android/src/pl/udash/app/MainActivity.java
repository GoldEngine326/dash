package pl.udash.app;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothGatt;
import android.bluetooth.BluetoothGattCallback;
import android.bluetooth.BluetoothGattCharacteristic;
import android.bluetooth.BluetoothGattDescriptor;
import android.bluetooth.BluetoothGattService;
import android.bluetooth.BluetoothManager;
import android.bluetooth.BluetoothProfile;
import android.bluetooth.le.BluetoothLeScanner;
import android.bluetooth.le.ScanCallback;
import android.bluetooth.le.ScanFilter;
import android.bluetooth.le.ScanResult;
import android.bluetooth.le.ScanSettings;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.DialogInterface;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelUuid;
import android.util.Base64;
import android.view.Window;
import android.webkit.JavascriptInterface;
import android.webkit.WebChromeClient;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.ArrayAdapter;

import java.io.OutputStream;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;

/**
 * uDash Android app: the dashboard panel (assets/index.html) in a WebView, with a native
 * Bluetooth LE bridge exposed to JavaScript as {@code AndroidBle}. assets/android-ble.js turns
 * the bridge into the small subset of the Web Bluetooth API the panel uses.
 * Protocol and UUIDs: see src/ble.rs in the firmware.
 */
public class MainActivity extends Activity {
    static final UUID SVC = UUID.fromString("5504a993-9e8f-4002-8719-98fcd08ab1dd");
    static final UUID CCCD = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb");
    static final String DEVICE_NAME = "uDash-S3";
    static final int REQ_PERMS = 1, REQ_ENABLE_BT = 2, REQ_SAVE_FILE = 3;
    static final int STATUS_INSUF_AUTH = 5, STATUS_INSUF_ENC = 15, STATUS_AUTH_FAIL = 137;

    private WebView web;
    private final Handler main = new Handler(Looper.getMainLooper());
    private BluetoothAdapter adapter;
    private BluetoothGatt gatt;
    private SharedPreferences prefs;
    private Updater updater;

    // Pending JS promises
    private int connectCb = -1;
    private int opCb = -1;
    private Runnable pendingAfterPermission;
    private String pendingSaveText;

    // Serialized GATT operations (Android allows one at a time)
    private final ArrayDeque<Runnable> ops = new ArrayDeque<>();
    private boolean opBusy = false;
    private BluetoothGattCharacteristic retryChr;
    private byte[] retryData;
    private boolean bondRetryDone = false;

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        requestWindowFeature(Window.FEATURE_NO_TITLE);
        getWindow().setStatusBarColor(Color.rgb(11, 14, 20));
        prefs = getSharedPreferences("udash", MODE_PRIVATE);
        BluetoothManager bm = (BluetoothManager) getSystemService(Context.BLUETOOTH_SERVICE);
        adapter = bm != null ? bm.getAdapter() : null;

        web = new WebView(this);
        web.setBackgroundColor(Color.rgb(11, 14, 20));
        WebSettings s = web.getSettings();
        s.setJavaScriptEnabled(true);
        s.setDomStorageEnabled(true);
        s.setDatabaseEnabled(true);
        s.setAllowFileAccess(true);
        s.setMediaPlaybackRequiresUserGesture(false);
        // Keep the layout as designed even when the phone uses a large system font
        s.setTextZoom(100);
        web.setWebViewClient(new WebViewClient());
        web.setWebChromeClient(new WebChromeClient());
        web.addJavascriptInterface(new Bridge(), "AndroidBle");
        setContentView(web);
        web.loadUrl("file:///android_asset/index.html");
        ensurePermissions(null);
        updater = new Updater(this, prefs);
        updater.checkOnStart();
    }

    @Override
    protected void onDestroy() {
        if (gatt != null) {
            gatt.close();
            gatt = null;
        }
        super.onDestroy();
    }

    // ------------------------------------------------------------------ JS helpers
    private void js(final String code) {
        main.post(new Runnable() {
            public void run() {
                if (web != null) web.evaluateJavascript(code, null);
            }
        });
    }

    private static String q(String s) {
        if (s == null) return "null";
        StringBuilder o = new StringBuilder("'");
        for (char c : s.toCharArray()) {
            if (c == '\'' || c == '\\') o.append('\\').append(c);
            else if (c == '\n') o.append("\\n");
            else if (c < 32) o.append(' ');
            else o.append(c);
        }
        return o.append('\'').toString();
    }

    private void resolve(int id, String payload) {
        if (id >= 0) js("window.__bleResolve(" + id + ",true," + q(payload) + ")");
    }

    private void reject(int id, String err) {
        if (id >= 0) js("window.__bleResolve(" + id + ",false," + q(err) + ")");
    }

    // ------------------------------------------------------------------ permissions
    private String[] neededPermissions() {
        if (Build.VERSION.SDK_INT >= 31) {
            return new String[]{"android.permission.BLUETOOTH_SCAN", "android.permission.BLUETOOTH_CONNECT",
                    Manifest.permission.ACCESS_FINE_LOCATION};
        }
        return new String[]{Manifest.permission.ACCESS_FINE_LOCATION};
    }

    private boolean hasPermissions() {
        for (String p : neededPermissions()) {
            if (checkSelfPermission(p) != PackageManager.PERMISSION_GRANTED) return false;
        }
        return true;
    }

    private void ensurePermissions(Runnable then) {
        if (hasPermissions()) {
            if (then != null) then.run();
            return;
        }
        pendingAfterPermission = then;
        requestPermissions(neededPermissions(), REQ_PERMS);
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] perms, int[] res) {
        if (code != REQ_PERMS) return;
        Runnable r = pendingAfterPermission;
        pendingAfterPermission = null;
        if (r != null) r.run();
    }

    // ------------------------------------------------------------------ device picker
    private void startPicker(final int cbId) {
        if (adapter == null) {
            reject(cbId, "Ten telefon nie ma Bluetooth");
            return;
        }
        if (!hasPermissions()) {
            reject(cbId, "Brak zgody na Bluetooth. Zezwól aplikacji w ustawieniach telefonu.");
            return;
        }
        if (!adapter.isEnabled()) {
            startActivityForResult(new Intent(BluetoothAdapter.ACTION_REQUEST_ENABLE), REQ_ENABLE_BT);
            reject(cbId, "Włącz Bluetooth i spróbuj ponownie");
            return;
        }
        final BluetoothLeScanner scanner = adapter.getBluetoothLeScanner();
        if (scanner == null) {
            reject(cbId, "Bluetooth niedostępny");
            return;
        }
        final List<BluetoothDevice> found = new ArrayList<>();
        final ArrayAdapter<String> items = new ArrayAdapter<>(this, android.R.layout.simple_list_item_1);
        final boolean[] done = {false};
        final ScanCallback cb = new ScanCallback() {
            @Override
            public void onScanResult(int type, ScanResult r) {
                BluetoothDevice d = r.getDevice();
                for (BluetoothDevice x : found) if (x.getAddress().equals(d.getAddress())) return;
                found.add(d);
                String name = d.getName() != null ? d.getName() : DEVICE_NAME;
                items.add(name + "   (" + d.getAddress() + ", " + r.getRssi() + " dBm)");
            }
        };
        // A display that Android already paired / connected to stops advertising (one link at a
        // time), so a scan alone would never find it: list the bonded uDash devices up front.
        try {
            for (BluetoothDevice b : adapter.getBondedDevices()) {
                String bn = b.getName();
                if (bn != null && bn.startsWith(DEVICE_NAME)) {
                    found.add(b);
                    items.add(bn + "   (" + b.getAddress() + ", sparowany)");
                }
            }
        } catch (SecurityException ignored) {
        }
        List<ScanFilter> filters = new ArrayList<>();
        filters.add(new ScanFilter.Builder().setServiceUuid(new ParcelUuid(SVC)).build());
        filters.add(new ScanFilter.Builder().setDeviceName(DEVICE_NAME).build());
        ScanSettings settings = new ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build();
        try {
            scanner.startScan(filters, settings, cb);
        } catch (SecurityException e) {
            reject(cbId, "Brak zgody na Bluetooth");
            return;
        }
        final AlertDialog dlg = new AlertDialog.Builder(this)
                .setTitle("Wybierz wyświetlacz (szukam…)")
                .setAdapter(items, new DialogInterface.OnClickListener() {
                    public void onClick(DialogInterface di, int which) {
                        done[0] = true;
                        stopScan(scanner, cb);
                        BluetoothDevice d = found.get(which);
                        prefs.edit().putString("addr", d.getAddress()).apply();
                        resolve(cbId, deviceJson(d));
                    }
                })
                .setNegativeButton("Anuluj", null)
                .create();
        dlg.setOnDismissListener(new DialogInterface.OnDismissListener() {
            public void onDismiss(DialogInterface di) {
                stopScan(scanner, cb);
                if (!done[0]) reject(cbId, "NotFoundError");
            }
        });
        dlg.show();
        main.postDelayed(new Runnable() {
            public void run() {
                stopScan(scanner, cb);
                if (dlg.isShowing()) dlg.setTitle(found.isEmpty()
                        ? "Nie znaleziono. Czy wyświetlacz jest włączony?"
                        : "Wybierz wyświetlacz");
            }
        }, 10000);
    }

    private void stopScan(BluetoothLeScanner s, ScanCallback cb) {
        try {
            s.stopScan(cb);
        } catch (Exception ignored) {
        }
    }

    private String deviceJson(BluetoothDevice d) {
        String name = d.getName() != null ? d.getName() : DEVICE_NAME;
        return "{\"id\":\"" + d.getAddress() + "\",\"name\":\"" + name.replace("\"", "") + "\"}";
    }

    // ------------------------------------------------------------------ GATT
    private BluetoothGattCharacteristic chr(String uuid) {
        if (gatt == null) return null;
        BluetoothGattService s = gatt.getService(SVC);
        return s == null ? null : s.getCharacteristic(UUID.fromString(uuid));
    }

    private void enqueue(Runnable op) {
        ops.add(op);
        if (!opBusy) nextOp();
    }

    private void nextOp() {
        Runnable r = ops.poll();
        opBusy = r != null;
        if (r != null) r.run();
    }

    private void finishOp(boolean ok, String err) {
        int id = opCb;
        opCb = -1;
        if (ok) resolve(id, "");
        else reject(id, err);
        nextOp();
    }

    private void doConnect(final String addr, final int cbId) {
        if (adapter == null || !hasPermissions()) {
            reject(cbId, "Brak zgody na Bluetooth");
            return;
        }
        if (gatt != null) {
            gatt.close();
            gatt = null;
        }
        ops.clear();
        opBusy = false;
        connectCb = cbId;
        BluetoothDevice d = adapter.getRemoteDevice(addr);
        gatt = d.connectGatt(this, false, gattCb, BluetoothDevice.TRANSPORT_LE);
        main.postDelayed(new Runnable() {
            public void run() {
                if (connectCb == cbId) {
                    connectCb = -1;
                    if (gatt != null) {
                        gatt.close();
                        gatt = null;
                    }
                    reject(cbId, "Brak odpowiedzi wyświetlacza");
                }
            }
        }, 15000);
    }

    private final BluetoothGattCallback gattCb = new BluetoothGattCallback() {
        @Override
        public void onConnectionStateChange(final BluetoothGatt g, final int status, final int state) {
            main.post(new Runnable() {
                public void run() {
                    if (g != gatt) return;
                    if (state == BluetoothProfile.STATE_CONNECTED) {
                        if (!g.requestMtu(247)) g.discoverServices();
                    } else if (state == BluetoothProfile.STATE_DISCONNECTED) {
                        g.close();
                        gatt = null;
                        ops.clear();
                        opBusy = false;
                        if (opCb >= 0) {
                            reject(opCb, "Rozłączono");
                            opCb = -1;
                        }
                        if (connectCb >= 0) {
                            reject(connectCb, "Nie udało się połączyć (" + status + ")");
                            connectCb = -1;
                        } else {
                            js("window.__bleDisconnected && window.__bleDisconnected()");
                        }
                    }
                }
            });
        }

        @Override
        public void onMtuChanged(final BluetoothGatt g, int mtu, int status) {
            main.post(new Runnable() {
                public void run() {
                    if (g == gatt) g.discoverServices();
                }
            });
        }

        @Override
        public void onServicesDiscovered(final BluetoothGatt g, final int status) {
            main.post(new Runnable() {
                public void run() {
                    if (g != gatt || connectCb < 0) return;
                    int id = connectCb;
                    connectCb = -1;
                    if (status == BluetoothGatt.GATT_SUCCESS && g.getService(SVC) != null) {
                        resolve(id, "");
                    } else {
                        reject(id, "To urządzenie nie jest wyświetlaczem uDash");
                        g.disconnect();
                    }
                }
            });
        }

        @Override
        public void onCharacteristicChanged(BluetoothGatt g, BluetoothGattCharacteristic c) {
            byte[] v = c.getValue();
            if (v == null) return;
            js("window.__bleNotify(" + q(c.getUuid().toString()) + "," + q(Base64.encodeToString(v, Base64.NO_WRAP)) + ")");
        }

        @Override
        public void onDescriptorWrite(BluetoothGatt g, BluetoothGattDescriptor d, final int status) {
            main.post(new Runnable() {
                public void run() {
                    finishOp(status == BluetoothGatt.GATT_SUCCESS, "Błąd subskrypcji (" + status + ")");
                }
            });
        }

        @Override
        public void onCharacteristicWrite(BluetoothGatt g, final BluetoothGattCharacteristic c, final int status) {
            main.post(new Runnable() {
                public void run() {
                    if (status == BluetoothGatt.GATT_SUCCESS) {
                        bondRetryDone = false;
                        finishOp(true, null);
                    } else if ((status == STATUS_INSUF_AUTH || status == STATUS_INSUF_ENC || status == STATUS_AUTH_FAIL)
                            && !bondRetryDone && gatt != null) {
                        // The board wants the PIN: pair, then repeat this write once.
                        bondRetryDone = true;
                        retryChr = c;
                        retryData = c.getValue();
                        waitForBondThenRetry();
                    } else {
                        finishOp(false, status == STATUS_INSUF_AUTH || status == STATUS_AUTH_FAIL
                                ? "Parowanie nieudane. Sprawdź PIN (domyślnie 123456)."
                                : "Błąd zapisu (" + status + ")");
                    }
                }
            });
        }
    };

    private void waitForBondThenRetry() {
        final BluetoothDevice d = gatt.getDevice();
        final BroadcastReceiver rcv = new BroadcastReceiver() {
            @Override
            public void onReceive(Context ctx, Intent i) {
                BluetoothDevice bd = i.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE);
                if (bd == null || !bd.getAddress().equals(d.getAddress())) return;
                int st = i.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, BluetoothDevice.BOND_NONE);
                if (st == BluetoothDevice.BOND_BONDED || st == BluetoothDevice.BOND_NONE) {
                    try {
                        unregisterReceiver(this);
                    } catch (Exception ignored) {
                    }
                    if (st == BluetoothDevice.BOND_BONDED && gatt != null && retryChr != null) {
                        retryChr.setValue(retryData);
                        retryChr.setWriteType(BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT);
                        if (!gatt.writeCharacteristic(retryChr)) finishOp(false, "Błąd zapisu");
                    } else {
                        finishOp(false, "Parowanie nieudane. Sprawdź PIN (domyślnie 123456).");
                    }
                }
            }
        };
        registerReceiver(rcv, new IntentFilter(BluetoothDevice.ACTION_BOND_STATE_CHANGED));
        if (d.getBondState() == BluetoothDevice.BOND_BONDED) {
            // Already bonded (Android paired on its own): just retry.
            try {
                unregisterReceiver(rcv);
            } catch (Exception ignored) {
            }
            retryChr.setValue(retryData);
            if (!gatt.writeCharacteristic(retryChr)) finishOp(false, "Błąd zapisu");
        } else if (d.getBondState() == BluetoothDevice.BOND_NONE) {
            d.createBond();
        }
    }

    // ------------------------------------------------------------------ JS bridge
    class Bridge {
        @JavascriptInterface
        public void requestDevice(final int id) {
            main.post(new Runnable() {
                public void run() {
                    ensurePermissions(new Runnable() {
                        public void run() {
                            startPicker(id);
                        }
                    });
                }
            });
        }

        @JavascriptInterface
        public void getDevices(final int id) {
            String addr = prefs.getString("addr", null);
            if (addr == null || adapter == null) resolve(id, "[]");
            else resolve(id, "[{\"id\":\"" + addr + "\",\"name\":\"" + DEVICE_NAME + "\"}]");
        }

        @JavascriptInterface
        public void connect(final int id, final String addr) {
            main.post(new Runnable() {
                public void run() {
                    doConnect(addr, id);
                }
            });
        }

        @JavascriptInterface
        public void disconnect() {
            main.post(new Runnable() {
                public void run() {
                    if (gatt != null) gatt.disconnect();
                }
            });
        }

        @JavascriptInterface
        public void enableNotify(final int id, final String uuid) {
            main.post(new Runnable() {
                public void run() {
                    enqueue(new Runnable() {
                        public void run() {
                            opCb = id;
                            BluetoothGattCharacteristic c = chr(uuid);
                            if (c == null) {
                                finishOp(false, "Brak charakterystyki");
                                return;
                            }
                            gatt.setCharacteristicNotification(c, true);
                            BluetoothGattDescriptor d = c.getDescriptor(CCCD);
                            if (d == null) {
                                finishOp(true, null);
                                return;
                            }
                            d.setValue(BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE);
                            if (!gatt.writeDescriptor(d)) finishOp(false, "Błąd subskrypcji");
                        }
                    });
                }
            });
        }

        @JavascriptInterface
        public void write(final int id, final String uuid, final String b64) {
            final byte[] data = Base64.decode(b64, Base64.DEFAULT);
            main.post(new Runnable() {
                public void run() {
                    enqueue(new Runnable() {
                        public void run() {
                            opCb = id;
                            BluetoothGattCharacteristic c = chr(uuid);
                            if (c == null) {
                                finishOp(false, "Nie połączono");
                                return;
                            }
                            c.setValue(data);
                            c.setWriteType(BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT);
                            if (!gatt.writeCharacteristic(c)) finishOp(false, "Błąd zapisu");
                        }
                    });
                }
            });
        }

        @JavascriptInterface
        public String appVersion() {
            return Updater.currentVersion(MainActivity.this);
        }

        @JavascriptInterface
        public void checkUpdate() {
            main.post(new Runnable() {
                public void run() {
                    updater.check(true);
                }
            });
        }

        @JavascriptInterface
        public void saveFile(final String name, final String text) {
            main.post(new Runnable() {
                public void run() {
                    pendingSaveText = text;
                    Intent i = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                    i.addCategory(Intent.CATEGORY_OPENABLE);
                    i.setType("text/csv");
                    i.putExtra(Intent.EXTRA_TITLE, name);
                    startActivityForResult(i, REQ_SAVE_FILE);
                }
            });
        }
    }

    @Override
    protected void onActivityResult(int req, int res, Intent data) {
        if (req == REQ_SAVE_FILE && res == RESULT_OK && data != null && pendingSaveText != null) {
            Uri uri = data.getData();
            try {
                OutputStream os = getContentResolver().openOutputStream(uri);
                os.write(pendingSaveText.getBytes("UTF-8"));
                os.close();
                js("typeof showToast==='function' && showToast('Zapisano plik')");
            } catch (Exception e) {
                js("typeof showToast==='function' && showToast('Nie udało się zapisać pliku', true)");
            }
            pendingSaveText = null;
        }
    }

    @Override
    public void onBackPressed() {
        if (web != null && web.canGoBack()) web.goBack();
        else super.onBackPressed();
    }
}
