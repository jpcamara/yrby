require "test_helper"

# The /laravel page is rendered by a Laravel Rust app, from the templates in
# site/laravel/views (see "The Laravel page" in the README). Rails can't
# render them, so these tests read them as text: that the copy of the site's
# chrome still matches the real one, and that the page still says what it
# should.
class LaravelPageTest < ActionDispatch::IntegrationTest
  VIEWS = Rails.root.join("laravel/views")

  def layout = VIEWS.join("layout.html").read.gsub("__YRBY_VERSION__", Y::VERSION)
  def page = VIEWS.join("room.html").read

  def element(html, name) = html[%r{<#{name}\b.*?</#{name}>}m].to_s.gsub(/\s+/, " ")

  test "the layout's header and footer are the site's" do
    get "/lexxy"

    assert_response :success
    assert_predicate element(response.body, "header"), :present?
    assert_equal element(response.body, "header"), element(layout, "header")
    assert_equal element(response.body, "footer"), element(layout, "footer")
  end

  test "the layout loads the site's stylesheet and keeps its content security policy" do
    get "/lexxy"
    policy = response.headers["content-security-policy"].split("; ").reject do |part|
      part.start_with?("frame-ancestors")
    end

    assert_includes layout, %(<link rel="stylesheet" href="/site.css?v=__SITE_CSS__">)
    # A meta tag can't carry frame-ancestors. The Laravel app answers with
    # X-Frame-Options instead.
    assert_includes layout, %(<meta http-equiv="Content-Security-Policy" content="#{policy.join("; ")}">)
    assert_includes layout, %(<link rel="canonical" href="https://yrby.dev/laravel">)
  end

  test "the page shows how yrby-laravel is used" do
    text = page

    assert_includes text, "Collaborative editing for Laravel Rust"
    assert_includes text, "route.documents(PostPolicy::edit);"
    assert_includes text, 'view("post", data! { body => post.document("body") })'
    assert_includes text, "{{ yrby_document(body) }}"
    assert_includes text, 'import "yrby-laravel/element";'
    assert_includes text, "useDocument(body, { user })"
    assert_includes text, 'inertia::render("Post", props! { body => post.document("body") })'
    assert_includes text, 'import { useDocument } from "yrby-laravel/vue";'
    assert_operator text.index("useDocument(body, { user })"), :<, text.index("{{ yrby_document(body) }}")
    refute_includes text, "experimental"
    assert_includes text, 'post.document("body").sync(&request).await'
    assert_includes text, 'post.document("body").to_html(&tiptap).await?'
    assert_includes text, 'DocumentOptions::new("body").encrypted()'
    refute_includes text, "Inject<Yrby>"
    refute_includes text, "YRBY_ENCRYPT"
  end

  test "the crate and the browser package install from their registries" do
    text = page

    assert_includes text, "yrby-laravel = &quot;0.1&quot;"
    assert_includes text, "https://crates.io/crates/yrby-laravel"
    assert_includes text, "npm install yrby-laravel yrby-client"
    assert_includes text, "https://www.npmjs.com/package/yrby-laravel"
    refute_includes text, "isn't on npm"
    refute_includes text, "git = &quot;https://github.com/jpcamara/yrby-laravel&quot;"
  end

  test "the page has an editor of its own, bound by the app's script" do
    text = page

    assert_includes text, %({{ yrby_document(body, id="editor", class="block") }})
    # The app's script binds these by their command, and shows the bar.
    assert_match(/<div id="editor-toolbar"[^>]* hidden>/, text)
    # #toolbar is the spreadsheet demo's, and site.css styles its buttons.
    refute_includes text, %(id="toolbar")
    %w[bold italic highlight link taskList codeBlock undo redo].each do |command|
      assert_includes text, %(data-command="#{command}")
    end
    assert_includes text, %(<script type="module" src="{{ base }}/build/room.js"></script>)
    assert_includes text, %(id="status")
    refute_includes text, "<iframe"
  end

  test "every code sample is wrapped so its braces aren't read as template syntax" do
    samples = page.scan(/\{% filter highlight\("\w+"\) %\}(.*?)\{% endfilter %\}/m).flatten

    assert_equal 13, samples.size
    samples.each { |sample| assert_match(/\A\{% raw %\}.*\{% endraw %\}\z/m, sample) }
  end
end
