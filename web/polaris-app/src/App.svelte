<script lang="ts">
  import { Activity, Cpu, Database, Settings, Sparkles } from "@lucide/svelte";
</script>

<main class="shell">
  <aside class="sidebar" aria-label="Primary">
    <div class="brand">
      <div class="mark"><Sparkles size={17} strokeWidth={1.8} /></div>
      <div>
        <div class="name">Polaris</div>
        <div class="sub">目标守护控制台</div>
      </div>
    </div>

    <nav>
      <button class="nav-item active" type="button"><Activity size={16} /> Tasks</button>
      <button class="nav-item" type="button"><Database size={16} /> Providers</button>
      <button class="nav-item" type="button"><Settings size={16} /> Settings</button>
    </nav>
  </aside>

  <section class="workspace">
    <header class="topbar">
      <div>
        <p class="eyebrow">DOM UI migration</p>
        <h1>中文与图标使用浏览器原生渲染</h1>
      </div>
      <div class="status"><Cpu size={15} /> Protocol ready</div>
    </header>

    <section class="panel">
      <div class="panel-head">
        <div>
          <h2>任务</h2>
          <p>同一套 TypeScript 前端将用于 hosted web 和桌面壳。</p>
        </div>
        <button class="primary" type="button">Run</button>
      </div>

      <div class="grid">
        <article>
          <span>Connection</span>
          <strong>Not connected</strong>
        </article>
        <article>
          <span>Protocol</span>
          <strong>Generated TS bindings</strong>
        </article>
        <article>
          <span>Fonts</span>
          <strong>System fallback, no bundled CJK</strong>
        </article>
      </div>
    </section>
  </section>
</main>

<style>
  .shell {
    display: grid;
    grid-template-columns: 248px minmax(0, 1fr);
    min-height: 100vh;
  }

  .sidebar {
    display: flex;
    flex-direction: column;
    gap: 28px;
    border-right: 1px solid #242b30;
    background: rgba(12, 15, 17, 0.86);
    padding: 18px 14px;
  }

  .brand {
    display: flex;
    align-items: center;
    gap: 11px;
    padding: 4px 4px 0;
  }

  .mark {
    display: grid;
    width: 34px;
    height: 34px;
    place-items: center;
    border: 1px solid #344047;
    border-radius: 8px;
    color: #71b2ff;
    background: #15191c;
  }

  .name {
    font-size: 14px;
    font-weight: 650;
    color: #f2f4f5;
  }

  .sub {
    color: #7c878e;
    font-size: 12px;
  }

  nav {
    display: grid;
    gap: 4px;
  }

  .nav-item {
    display: flex;
    align-items: center;
    gap: 9px;
    width: 100%;
    min-height: 34px;
    border: 0;
    border-radius: 7px;
    color: #aeb8be;
    background: transparent;
    padding: 0 10px;
    text-align: left;
  }

  .nav-item.active,
  .nav-item:hover {
    color: #f2f4f5;
    background: #15191c;
  }

  .workspace {
    min-width: 0;
    padding: 28px;
  }

  .topbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 20px;
    margin-bottom: 22px;
  }

  .eyebrow {
    margin: 0 0 5px;
    color: #7c878e;
    font-size: 12px;
  }

  h1,
  h2,
  p {
    margin: 0;
  }

  h1 {
    font-size: 22px;
    font-weight: 680;
    letter-spacing: 0;
  }

  .status {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    min-height: 32px;
    border: 1px solid #263038;
    border-radius: 7px;
    color: #aeb8be;
    background: #101315;
    padding: 0 10px;
    white-space: nowrap;
  }

  .panel {
    border: 1px solid #242b30;
    border-radius: 8px;
    background: #101315;
  }

  .panel-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    border-bottom: 1px solid #242b30;
    padding: 18px;
  }

  .panel-head h2 {
    margin-bottom: 4px;
    font-size: 15px;
    font-weight: 650;
  }

  .panel-head p,
  article span {
    color: #7c878e;
  }

  .primary {
    min-width: 72px;
    height: 32px;
    border: 0;
    border-radius: 7px;
    color: #ffffff;
    background: #4f9cf9;
  }

  .grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 1px;
    background: #242b30;
  }

  article {
    display: grid;
    gap: 8px;
    min-height: 94px;
    background: #101315;
    padding: 18px;
  }

  article strong {
    font-size: 14px;
    font-weight: 620;
  }

  @media (max-width: 760px) {
    .shell {
      grid-template-columns: 1fr;
    }

    .sidebar {
      border-right: 0;
      border-bottom: 1px solid #242b30;
    }

    nav {
      grid-template-columns: repeat(3, minmax(0, 1fr));
    }

    .workspace {
      padding: 18px;
    }

    .topbar,
    .panel-head {
      align-items: stretch;
      flex-direction: column;
    }

    .grid {
      grid-template-columns: 1fr;
    }
  }
</style>
